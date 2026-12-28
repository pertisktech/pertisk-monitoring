use anyhow::Result;
use pertisk_common::*;
use pertisk_storage::{Metadata, TelemetryStore};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

const KINDS: &[(&str, &str)] = &[
    ("Node", "/api/v1/nodes"),
    ("Namespace", "/api/v1/namespaces"),
    ("Pod", "/api/v1/pods"),
    ("Deployment", "/apis/apps/v1/deployments"),
    ("ReplicaSet", "/apis/apps/v1/replicasets"),
    ("StatefulSet", "/apis/apps/v1/statefulsets"),
    ("DaemonSet", "/apis/apps/v1/daemonsets"),
    ("Job", "/apis/batch/v1/jobs"),
    ("CronJob", "/apis/batch/v1/cronjobs"),
    ("Service", "/api/v1/services"),
];

fn s<'a>(v: &'a Value, path: &str) -> &'a str {
    v.pointer(path).and_then(Value::as_str).unwrap_or("")
}

pub fn convert(kind: &str, v: &Value, cluster: &str) -> ResourceRecord {
    let name = s(v, "/metadata/name").to_string();
    let mut r = Resource {
        cluster_id: cluster.into(),
        namespace: s(v, "/metadata/namespace").into(),
        node: s(v, "/spec/nodeName").into(),
        ..Default::default()
    };
    if let Some(labels) = v.pointer("/metadata/labels").and_then(Value::as_object) {
        r.labels = labels
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
            .collect();
    }
    let mut status = s(v, "/status/phase").to_string();
    let mut restarts = 0;
    if kind == "Node" {
        r.node = name.clone();
        status = "NotReady".into();
        if let Some(conditions) = v.pointer("/status/conditions").and_then(Value::as_array) {
            for c in conditions {
                if s(c, "/type") == "Ready" && s(c, "/status") == "True" {
                    status = "Ready".into();
                }
            }
        }
    } else if kind == "Pod" {
        r.pod = name.clone();
        r.pod_uid = s(v, "/metadata/uid").into();
        if let Some(owner) = v.pointer("/metadata/ownerReferences/0") {
            r.workload_kind = s(owner, "/kind").into();
            r.workload_name = s(owner, "/name").into();
        }
        if let Some(containers) = v
            .pointer("/status/containerStatuses")
            .and_then(Value::as_array)
        {
            for c in containers {
                restarts += c.get("restartCount").and_then(Value::as_i64).unwrap_or(0);
                let waiting = s(c, "/state/waiting/reason");
                if !waiting.is_empty() {
                    status = waiting.into();
                }
                let terminated = s(c, "/state/terminated/reason");
                if terminated == "OOMKilled" {
                    status = terminated.into();
                }
            }
        }
    } else {
        r.workload_kind = kind.into();
        r.workload_name = name.clone();
    }
    if status.is_empty() {
        status = "Active".into();
    }
    let containers: Vec<Value> = v
        .pointer("/spec/containers")
        .and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .map(|c| json!({"name": c["name"], "image": c["image"], "resources": c["resources"]}))
                .collect()
        })
        .unwrap_or_default();
    ResourceRecord {
        kind: kind.into(),
        uid: s(v, "/metadata/uid").into(),
        name,
        resource: r,
        status,
        details: json!({
            "created": v.pointer("/metadata/creationTimestamp"),
            "restarts": restarts,
            "containers": containers,
            "capacity": v.pointer("/status/capacity"),
            "allocatable": v.pointer("/status/allocatable"),
            "conditions": v.pointer("/status/conditions"),
            "replicas": v.pointer("/status/replicas"),
            "ready_replicas": v.pointer("/status/readyReplicas"),
            "desired_replicas": v.pointer("/spec/replicas"),
        }),
    }
}

async fn list(client: &kube::Client, path: &str) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut continuation = String::new();
    loop {
        let mut uri = format!("{path}?limit=500");
        if !continuation.is_empty() {
            let encoded: String =
                url::form_urlencoded::byte_serialize(continuation.as_bytes()).collect();
            uri.push_str(&format!("&continue={encoded}"));
        }
        let req = http::Request::builder().uri(uri).body(Vec::new())?;
        let page: Value = client.request(req).await?;
        if let Some(items) = page.get("items").and_then(Value::as_array) {
            out.extend(items.iter().cloned());
        }
        continuation = s(&page, "/metadata/continue").to_string();
        if continuation.is_empty() {
            break;
        }
    }
    Ok(out)
}

fn parse_time(v: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(v)
        .ok()
        .map(|t| t.timestamp_millis())
}

pub fn convert_event(v: &Value, cluster: &str) -> EventRecord {
    let timestamp = [
        "/series/lastObservedTime",
        "/lastTimestamp",
        "/eventTime",
        "/metadata/creationTimestamp",
    ]
    .iter()
    .find_map(|p| parse_time(s(v, p)))
    .unwrap_or_else(now_ms);
    let kind = s(v, "/involvedObject/kind");
    let name = s(v, "/involvedObject/name");
    let uid = s(v, "/metadata/uid");
    let count = v
        .get("count")
        .and_then(Value::as_i64)
        .or_else(|| v.pointer("/series/count").and_then(Value::as_i64))
        .unwrap_or(1);
    EventRecord {
        timestamp,
        record_id: hash(format!("{uid}:{timestamp}:{count}")),
        resource: Resource {
            cluster_id: cluster.into(),
            namespace: s(v, "/involvedObject/namespace").into(),
            node: if kind == "Node" {
                name.into()
            } else {
                s(v, "/source/host").into()
            },
            pod: if kind == "Pod" {
                name.into()
            } else {
                String::new()
            },
            pod_uid: if kind == "Pod" {
                s(v, "/involvedObject/uid").into()
            } else {
                String::new()
            },
            ..Default::default()
        },
        event_type: s(v, "/type").into(),
        reason: s(v, "/reason").into(),
        message: s(v, "/message").into(),
        count,
    }
}

pub async fn run(cluster: String, metadata: Arc<Metadata>, storage: Arc<dyn TelemetryStore>) {
    loop {
        match kube::Client::try_default().await {
            Ok(client) => {
                let mut seen: BTreeMap<String, i64> = BTreeMap::new();
                loop {
                    if let Err(e) =
                        sync(&client, &cluster, &metadata, storage.as_ref(), &mut seen).await
                    {
                        tracing::warn!("Kubernetes synchronization failed: {e:#}");
                        let _ = metadata.put(
                            "system",
                            "kubernetes",
                            &json!({"connected": false, "error": e.to_string()}),
                        );
                    }
                    tokio::time::sleep(Duration::from_secs(15)).await;
                }
            }
            Err(e) => {
                tracing::warn!("Kubernetes client unavailable: {e}");
                let _ = metadata.put(
                    "system",
                    "kubernetes",
                    &json!({"connected": false, "error": e.to_string()}),
                );
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        }
    }
}

async fn sync(
    client: &kube::Client,
    cluster: &str,
    metadata: &Metadata,
    storage: &dyn TelemetryStore,
    seen: &mut BTreeMap<String, i64>,
) -> Result<()> {
    let mut resources = Vec::new();
    let mut replica_owners = BTreeMap::new();
    for (kind, path) in KINDS {
        for item in list(client, path).await? {
            let r = convert(kind, &item, cluster);
            if *kind == "ReplicaSet" {
                if let Some(owner) = item.pointer("/metadata/ownerReferences/0") {
                    replica_owners.insert(
                        (r.resource.namespace.clone(), r.name.clone()),
                        (s(owner, "/kind").to_string(), s(owner, "/name").to_string()),
                    );
                }
            }
            resources.push((format!("{kind}/{}", r.uid), r));
        }
    }
    for (_, r) in &mut resources {
        if r.kind == "Pod" && r.resource.workload_kind == "ReplicaSet" {
            if let Some((kind, name)) = replica_owners.get(&(
                r.resource.namespace.clone(),
                r.resource.workload_name.clone(),
            )) {
                r.resource.workload_kind = kind.clone();
                r.resource.workload_name = name.clone();
            }
        }
    }
    metadata.replace("resources", &resources)?;
    metadata.put(
        "system",
        "kubernetes",
        &json!({"connected": true, "updated": now_ms(), "resources": resources.len()}),
    )?;

    let events = list(client, "/api/v1/events").await?;
    let pending: Vec<_> = events
        .iter()
        .map(|v| convert_event(v, cluster))
        .filter(|e| !seen.contains_key(&e.record_id))
        .collect();
    for chunk in pending.chunks(200) {
        let batch = Batch {
            events: chunk.to_vec(),
            ..Default::default()
        };
        storage.write(&batch).await?;
        for e in chunk {
            seen.insert(e.record_id.clone(), e.timestamp);
        }
    }
    let current: std::collections::HashSet<_> = events
        .iter()
        .map(|v| convert_event(v, cluster).record_id)
        .collect();
    seen.retain(|k, _| current.contains(k));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_pod_status() {
        let p = json!({
            "metadata": {"name": "web", "uid": "u1", "namespace": "default"},
            "spec": {"nodeName": "node1"},
            "status": {"phase": "Running", "containerStatuses": [
                {"restartCount": 2, "state": {"waiting": {"reason": "CrashLoopBackOff"}}}
            ]}
        });
        let r = convert("Pod", &p, "c1");
        assert_eq!(r.status, "CrashLoopBackOff");
        assert_eq!(r.resource.pod_uid, "u1");
        assert_eq!(r.details["restarts"], 2);
    }
}
