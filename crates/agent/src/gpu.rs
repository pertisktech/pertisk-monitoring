use crate::{scrape, ScrapeTarget};
use pertisk_common::*;
use serde_json::Value;

pub fn discover(pods: &[Value], node: &str, cluster: &str) -> Vec<ScrapeTarget> {
    let mut targets = Vec::new();
    for p in pods {
        let labels = &p["metadata"]["labels"];
        let named = [
            "app",
            "app.kubernetes.io/name",
            "app.kubernetes.io/instance",
            "k8s-app",
        ]
        .iter()
        .filter_map(|k| labels[*k].as_str())
        .any(is_exporter);
        let containers = p["spec"]["containers"].as_array();
        let container = containers.and_then(|cs| {
            cs.iter().find(|c| {
                c["name"].as_str().map(is_exporter).unwrap_or(false)
                    || c["image"]
                        .as_str()
                        .map(|i| i.contains("dcgm-exporter"))
                        .unwrap_or(false)
            })
        });
        if !named && container.is_none() {
            continue;
        }
        let mut port = 9400u16;
        if let Some(cs) = containers {
            'outer: for c in cs {
                if let Some(ports) = c["ports"].as_array() {
                    for candidate in ports {
                        if let Some(n) = candidate["containerPort"]
                            .as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                        {
                            if n > 0 {
                                port = n;
                                if candidate["name"].as_str() == Some("gpu-metrics") || n == 9400 {
                                    break 'outer;
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut pod = p.clone();
        // Reuse discovery restrictions by constructing an annotated copy.
        if !pod["metadata"]["annotations"].is_object() {
            pod["metadata"]["annotations"] = serde_json::json!({});
        }
        pod["metadata"]["annotations"]["pertisk.io/scrape"] = "true".into();
        pod["metadata"]["annotations"]["pertisk.io/port"] = port.to_string().into();
        pod["metadata"]["annotations"]["pertisk.io/path"] = "/metrics".into();
        targets.extend(crate::discovered_targets(&[pod], node, cluster));
    }
    targets
}

fn is_exporter(s: &str) -> bool {
    matches!(s, "dcgm-exporter" | "nvidia-dcgm-exporter")
}

pub fn convert(scraped: Vec<MetricRecord>, node: &Resource, pods: &[Value]) -> Vec<MetricRecord> {
    let mut out = Vec::new();
    for mut m in scraped {
        let (name, multiplier) = match m.name.as_str() {
            "DCGM_FI_DEV_GPU_UTIL" => ("gpu_utilization_percent", 1.0),
            "DCGM_FI_DEV_MEM_COPY_UTIL" => ("gpu_memory_utilization_percent", 1.0),
            "DCGM_FI_DEV_FB_USED" => ("gpu_memory_used_bytes", 1024.0 * 1024.0),
            "DCGM_FI_DEV_FB_FREE" => ("gpu_memory_free_bytes", 1024.0 * 1024.0),
            "DCGM_FI_DEV_FB_RESERVED" => ("gpu_memory_reserved_bytes", 1024.0 * 1024.0),
            "DCGM_FI_DEV_GPU_TEMP" => ("gpu_temperature_celsius", 1.0),
            "DCGM_FI_DEV_MEMORY_TEMP" => ("gpu_memory_temperature_celsius", 1.0),
            "DCGM_FI_DEV_POWER_USAGE" => ("gpu_power_watts", 1.0),
            "DCGM_FI_DEV_XID_ERRORS" => ("gpu_xid_errors", 1.0),
            _ => continue,
        };
        let mut resource = node.clone();
        if let (Some(ns), Some(pod)) = (m.labels.get("namespace"), m.labels.get("pod")) {
            if let Some(p) = pods.iter().find(|p| {
                p["metadata"]["namespace"].as_str() == Some(ns)
                    && p["metadata"]["name"].as_str() == Some(pod)
            }) {
                resource = crate::pod_resource(p, &node.node, &node.cluster_id);
                resource.container = m.labels.get("container").cloned().unwrap_or_default();
            }
        }
        m.name = name.into();
        m.value *= multiplier;
        m.resource = resource;
        m.metric_type = MetricType::Gauge;
        m.labels.retain(|k, _| {
            matches!(
                k.as_str(),
                "gpu" | "UUID" | "device" | "modelName" | "GPU_I_ID" | "GPU_I_PROFILE"
            )
        });
        out.push(m);
    }
    out
}

pub async fn collect(
    client: &reqwest::Client,
    configured: Option<&str>,
    pods: &[Value],
    node: &Resource,
) -> Vec<MetricRecord> {
    let targets = if let Some(url) = configured {
        vec![ScrapeTarget {
            url: url.to_string(),
            resource: node.clone(),
        }]
    } else {
        discover(pods, &node.node, &node.cluster_id)
    };
    if targets.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for target in targets {
        match scrape(client, &target).await {
            Ok(m) => out.extend(convert(m, node, pods)),
            Err(e) => tracing::warn!("GPU metrics scrape failed: {e:#}"),
        }
    }
    let available = !out.is_empty();
    out.push(MetricRecord {
        timestamp: now_ms(),
        record_id: uuid::Uuid::new_v4().to_string(),
        resource: node.clone(),
        name: "node_sensor_available".into(),
        metric_type: MetricType::Gauge,
        value: if available { 1.0 } else { 0.0 },
        labels: [("sensor".to_string(), "gpu".to_string())]
            .into_iter()
            .collect(),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn discovers_and_converts_dcgm_metrics() {
        let pods = vec![json!({
            "metadata":{"name":"exporter","namespace":"gpu","uid":"u1",
                "labels":{"app":"nvidia-dcgm-exporter"}},
            "spec":{"containers":[{"name":"exporter","ports":[{"containerPort":9400,"name":"gpu-metrics"}]}]},
            "status":{"podIP":"10.0.0.2","phase":"Running"}
        })];
        let targets = discover(&pods, "n", "c");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].url, "http://10.0.0.2:9400/metrics");
        let node = Resource {
            node: "n".into(),
            ..Default::default()
        };
        let parsed = crate::metrics::parse_prometheus(
            "DCGM_FI_DEV_GPU_UTIL{gpu=\"0\",namespace=\"gpu\",pod=\"exporter\"} 75\nDCGM_FI_DEV_FB_USED{gpu=\"0\"} 2\nother 1\n",
            &node,
            100,
        );
        let m = convert(parsed, &node, &pods);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].value, 75.0);
        assert_eq!(m[0].resource.pod_uid, "u1");
        assert_eq!(m[1].value, 2.0 * 1024.0 * 1024.0);
    }
}
