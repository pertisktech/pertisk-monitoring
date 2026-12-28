use anyhow::Result;
use pertisk_common::*;
use pertisk_storage::{Metadata, TelemetryStore};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

mod watch;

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
    let shared = loop {
        match watch::State::new(cluster.clone(), metadata.clone()) {
            Ok(state) => break std::sync::Arc::new(std::sync::Mutex::new(state)),
            Err(e) => {
                tracing::warn!("Cannot load Kubernetes resource metadata: {e:#}");
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        }
    };
    loop {
        match kube::Client::try_default().await {
            Ok(client) => {
                let valid_until = *client.valid_until();
                let mut tasks = watch::start(
                    client,
                    shared.clone(),
                    storage.clone(),
                    watch::Timing::default(),
                );
                let expiration = async {
                    match valid_until {
                        Some(t) => {
                            let ms = (t - chrono::Utc::now()).num_milliseconds().max(0) as u64;
                            tokio::time::sleep(Duration::from_millis(ms)).await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::select! {
                    _ = expiration => {
                        tracing::info!("Kubernetes credentials expired; reconnecting");
                    }
                    ended = tasks.join_next() => {
                        tracing::warn!("Kubernetes watch task stopped: {ended:?}");
                    }
                }
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                tokio::time::sleep(Duration::from_secs(1)).await;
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

#[cfg(test)]
mod watch_tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc;

    #[derive(Default)]
    struct Store {
        events: Mutex<Vec<EventRecord>>,
    }

    impl TelemetryStore for Store {
        fn write<'a>(&'a self, batch: &'a Batch) -> pertisk_storage::StorageFuture<'a, ()> {
            Box::pin(async move {
                self.events.lock().unwrap().extend(batch.events.clone());
                Ok(())
            })
        }
        fn query<'a>(
            &'a self,
            _signal: pertisk_storage::Signal,
            _query: &'a Query,
            _scope: &'a pertisk_storage::Scope,
        ) -> pertisk_storage::StorageFuture<'a, pertisk_storage::Page<Value>> {
            Box::pin(async { anyhow::bail!("unused") })
        }
        fn metric_names<'a>(
            &'a self,
            _query: &'a Query,
            _scope: &'a pertisk_storage::Scope,
        ) -> pertisk_storage::StorageFuture<'a, Vec<String>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn health(&self) -> pertisk_storage::StorageFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    fn pod(uid: &str, rv: &str, restarts: i64) -> Value {
        json!({
            "metadata":{"name":"web","namespace":"default","uid":uid,"resourceVersion":rv,
                "ownerReferences":[{"kind":"ReplicaSet","name":"web-rs"}]},
            "spec":{"nodeName":"n"},
            "status":{"phase":"Running","containerStatuses":[{"restartCount":restarts}]}
        })
    }

    async fn wait_for(mut condition: impl FnMut() -> bool) {
        for _ in 0..200 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("condition was not met before timeout");
    }

    struct Connection {
        uri: String,
        tx: mpsc::UnboundedSender<Value>,
    }

    #[tokio::test]
    async fn streams_reconnects_relists_and_retains_deleted_pods() {
        pertisk_common::transport::install_crypto();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (connections, mut incoming) = mpsc::unbounded_channel::<Connection>();
        let lists = Arc::new(Mutex::new(0usize));
        let list_count = lists.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let connections = connections.clone();
                let list_count = list_count.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    let request = String::from_utf8_lossy(&request);
                    let uri = request.split_whitespace().nth(1).unwrap_or("").to_string();
                    if uri.contains("watch=true") {
                        let header = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                        if socket.write_all(header.as_bytes()).await.is_err() {
                            return;
                        }
                        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
                        let _ = connections.send(Connection { uri, tx });
                        while let Some(v) = rx.recv().await {
                            let mut data = serde_json::to_vec(&v).unwrap();
                            data.push(b'\n');
                            let mut chunk = format!("{:x}\r\n", data.len()).into_bytes();
                            chunk.extend(data);
                            chunk.extend_from_slice(b"\r\n");
                            if socket.write_all(&chunk).await.is_err() {
                                return;
                            }
                        }
                        let _ = socket.write_all(b"0\r\n\r\n").await;
                    } else {
                        let n = {
                            let mut count = list_count.lock().unwrap();
                            *count += 1;
                            *count
                        };
                        let body = if uri.starts_with("/api/v1/events") {
                            json!({"metadata":{"resourceVersion":"20"},"items":[]})
                        } else if n == 1 {
                            json!({"metadata":{"resourceVersion":"10"},"items":[pod("p1","10",0)]})
                        } else {
                            json!({"metadata":{"resourceVersion":"20"},"items":[pod("p3","20",0)]})
                        }
                        .to_string();
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = socket.write_all(response.as_bytes()).await;
                    }
                });
            }
        });

        let dir =
            std::env::temp_dir().join(format!("pertisk-watch-{}-{}", std::process::id(), now_ms()));
        let metadata = Arc::new(Metadata::open(&dir.join("meta.redb")).unwrap());
        let store = Arc::new(Store::default());
        let shared = Arc::new(Mutex::new(
            watch::State::new("c".into(), metadata.clone()).unwrap(),
        ));
        let client =
            kube::Client::try_from(kube::Config::new(format!("http://{addr}").parse().unwrap()))
                .unwrap();
        let timing = watch::Timing {
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(50),
        };
        let task = tokio::spawn(watch::watch_kind(
            client.clone(),
            "Pod",
            "/api/v1/pods",
            shared.clone(),
            store.clone(),
            timing,
        ));

        let next = async |rx: &mut mpsc::UnboundedReceiver<Connection>| {
            tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap()
        };
        let first = next(&mut incoming).await;
        assert!(first.uri.contains("resourceVersion=10"));
        first
            .tx
            .send(json!({"type":"MODIFIED","object":pod("p1","11",2)}))
            .unwrap();
        first
            .tx
            .send(json!({"type":"ADDED","object":pod("p2","12",0)}))
            .unwrap();
        first
            .tx
            .send(json!({"type":"BOOKMARK","object":{"metadata":{"resourceVersion":"13"}}}))
            .unwrap();
        wait_for(|| {
            metadata
                .get::<ResourceRecord>("resources", "Pod/p1")
                .unwrap()
                .map(|r| r.details["restarts"] == 2)
                .unwrap_or(false)
                && metadata
                    .get::<ResourceRecord>("resources", "Pod/p2")
                    .unwrap()
                    .is_some()
        })
        .await;

        first
            .tx
            .send(json!({"type":"DELETED","object":pod("p1","14",2)}))
            .unwrap();
        wait_for(|| {
            metadata
                .get::<ResourceRecord>("deleted_resources", "Pod/p1")
                .unwrap()
                .is_some()
        })
        .await;
        assert!(metadata
            .get::<ResourceRecord>("resources", "Pod/p1")
            .unwrap()
            .is_none());

        // A closed stream reconnects from the latest resource version.
        drop(first);
        let second = next(&mut incoming).await;
        assert!(second.uri.contains("resourceVersion=14"), "{}", second.uri);
        second
            .tx
            .send(json!({"type":"ERROR","object":{"kind":"Status","code":410,"reason":"Expired"}}))
            .unwrap();

        let third = next(&mut incoming).await;
        assert!(third.uri.contains("resourceVersion=20"), "{}", third.uri);
        let current: Vec<String> = metadata
            .list::<ResourceRecord>("resources")
            .unwrap()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(current, vec!["Pod/p3"]);
        assert!(metadata
            .get::<ResourceRecord>("deleted_resources", "Pod/p2")
            .unwrap()
            .is_some());

        // Kubernetes events are streamed and deduplicated.
        let event_task = tokio::spawn(watch::watch_kind(
            client,
            "Event",
            "/api/v1/events",
            shared,
            store.clone(),
            timing,
        ));
        let events = next(&mut incoming).await;
        let event = json!({
            "metadata":{"uid":"e1","resourceVersion":"21"},
            "involvedObject":{"kind":"Pod","name":"web","namespace":"default","uid":"p3"},
            "reason":"Started","type":"Normal","count":1,
            "lastTimestamp":"2026-12-28T00:00:00Z"
        });
        events
            .tx
            .send(json!({"type":"ADDED","object":event}))
            .unwrap();
        events
            .tx
            .send(json!({"type":"MODIFIED","object":event}))
            .unwrap();
        wait_for(|| !store.events.lock().unwrap().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(store.events.lock().unwrap().len(), 1);

        task.abort();
        event_task.abort();
        server.abort();
        let _ = task.await;
        let _ = event_task.await;
        drop(metadata);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resolves_replicaset_owners_arriving_after_pods() {
        let dir = std::env::temp_dir().join(format!(
            "pertisk-watch-owner-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let metadata = Arc::new(Metadata::open(&dir.join("meta.redb")).unwrap());
        let mut state = watch::State::new("c".into(), metadata.clone()).unwrap();
        state.apply("Pod", "ADDED", &pod("p1", "1", 0)).unwrap();
        state
            .apply(
                "ReplicaSet",
                "ADDED",
                &json!({"metadata":{"name":"web-rs","namespace":"default","uid":"rs",
                    "ownerReferences":[{"kind":"Deployment","name":"web"}]}}),
            )
            .unwrap();
        let r: ResourceRecord = metadata.get("resources", "Pod/p1").unwrap().unwrap();
        assert_eq!(r.resource.workload_kind, "Deployment");
        assert_eq!(r.resource.workload_name, "web");
        drop(state);
        drop(metadata);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
