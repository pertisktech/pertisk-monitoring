mod api_logs;
mod containers;
mod gpu;
mod logs;
mod metrics;
mod pattern;
mod scrape;
mod spool;

use scrape::{discovered_targets, scrape, ScrapeTarget};
use spool::Spool;

use anyhow::{Context, Result};
use pertisk_common::{transport::TransportClient, *};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

struct Discovery {
    client: reqwest::Client,
    base: String,
    token_path: String,
}

impl Discovery {
    fn in_cluster() -> Result<Option<Self>> {
        let (Ok(host), Ok(port)) = (
            std::env::var("KUBERNETES_SERVICE_HOST"),
            std::env::var("KUBERNETES_SERVICE_PORT"),
        ) else {
            return Ok(None);
        };
        let dir = "/var/run/secrets/kubernetes.io/serviceaccount";
        let ca = std::fs::read(format!("{dir}/ca.crt"))?;
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host
        };
        Ok(Some(Self {
            client: reqwest::Client::builder()
                .add_root_certificate(reqwest::Certificate::from_pem(&ca)?)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()?,
            base: format!("https://{host}:{port}"),
            token_path: format!("{dir}/token"),
        }))
    }

    async fn pods(&self, node: &str, cluster: &str) -> Result<Vec<serde_json::Value>> {
        let token = std::fs::read_to_string(&self.token_path)?;
        let mut pods = Vec::new();
        let mut continuation = String::new();
        loop {
            let mut query = vec![
                ("fieldSelector", format!("spec.nodeName={node}")),
                ("limit", "500".to_string()),
            ];
            if !continuation.is_empty() {
                query.push(("continue", continuation.clone()));
            }
            let mut response = self
                .client
                .get(format!("{}/api/v1/pods", self.base))
                .query(&query)
                .bearer_auth(token.trim())
                .send()
                .await?
                .error_for_status()?;
            let mut data = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                anyhow::ensure!(
                    data.len() + chunk.len() <= 32 * 1024 * 1024,
                    "Kubernetes pod list exceeds 32 MiB"
                );
                data.extend_from_slice(&chunk);
            }
            let page: serde_json::Value = serde_json::from_slice(&data)?;
            let items = page["items"]
                .as_array()
                .context("Kubernetes pod list has no items")?;
            pods.extend(
                items
                    .iter()
                    .filter(|p| {
                        p["spec"]["nodeName"]
                            .as_str()
                            .map(|n| n == node)
                            .unwrap_or(true)
                    })
                    .cloned(),
            );
            continuation = page["metadata"]["continue"]
                .as_str()
                .unwrap_or("")
                .to_string();
            if continuation.is_empty() {
                break;
            }
        }
        let _ = cluster;
        Ok(pods)
    }
}

fn pod_resource(p: &serde_json::Value, node: &str, cluster: &str) -> Resource {
    let text = |path: &str| {
        p.pointer(path)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    Resource {
        cluster_id: cluster.into(),
        node: node.into(),
        namespace: text("/metadata/namespace"),
        pod: text("/metadata/name"),
        pod_uid: text("/metadata/uid"),
        workload_kind: text("/metadata/ownerReferences/0/kind"),
        workload_name: text("/metadata/ownerReferences/0/name"),
        labels: p
            .pointer("/metadata/labels")
            .and_then(|v| v.as_object())
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.into())))
                    .collect()
            })
            .unwrap_or_default(),
        ..Default::default()
    }
}

fn demo_batch(resource: &Resource, tick: u64, counters: &mut [f64; 6]) -> Batch {
    let mut b = Batch::default();
    let now = now_ms();
    let mut r = resource.clone();
    r.namespace = "demo".into();
    r.pod = "web-demo".into();
    r.pod_uid = "demo-pod".into();
    r.container = "web".into();
    r.workload_kind = "Deployment".into();
    r.workload_name = "web".into();
    let wave = (tick as f64 / 3.0).sin();

    let mut add =
        |name: &str, value: f64, kind: MetricType, labels: &[(&str, &str)], res: &Resource| {
            b.metrics.push(MetricRecord {
                timestamp: now,
                record_id: uuid::Uuid::new_v4().to_string(),
                resource: res.clone(),
                name: name.into(),
                metric_type: kind,
                value,
                labels: labels
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            });
        };
    use MetricType::{Counter, Gauge, Histogram};
    for (name, value) in [
        ("node_cpu_usage_percent", 35.0 + wave * 15.0),
        ("node_memory_usage_percent", 52.0 + wave * 5.0),
        ("node_memory_total_bytes", 8.0 * 1024.0 * 1024.0 * 1024.0),
        (
            "node_memory_used_bytes",
            (52.0 + wave * 5.0) / 100.0 * 8.0 * 1024.0 * 1024.0 * 1024.0,
        ),
        ("node_disk_total_bytes", 100.0 * 1024.0 * 1024.0 * 1024.0),
        ("node_disk_used_bytes", 42.0 * 1024.0 * 1024.0 * 1024.0),
        (
            "node_network_receive_bytes_per_second",
            120000.0 + wave * 40000.0,
        ),
        (
            "node_network_transmit_bytes_per_second",
            80000.0 + wave * 20000.0,
        ),
        ("node_temperature_celsius", 48.0 + wave * 3.0),
    ] {
        add(name, value, Gauge, &[], resource);
    }
    add("container_cpu_cores", 0.2 + wave * 0.05, Gauge, &[], &r);
    add(
        "container_memory_usage_bytes",
        128.0 * 1024.0 * 1024.0,
        Gauge,
        &[],
        &r,
    );
    counters[0] += 20.0;
    counters[1] += (tick % 2) as f64;
    add(
        "http_requests_total",
        counters[0],
        Counter,
        &[("path", "/api/orders"), ("status", "200")],
        &r,
    );
    add(
        "http_requests_total",
        counters[1],
        Counter,
        &[("path", "/api/orders"), ("status", "500")],
        &r,
    );
    let total = counters[0] + counters[1];
    for (le, fraction) in [
        ("0.05", 0.4),
        ("0.1", 0.7),
        ("0.25", 0.92),
        ("0.5", 0.99),
        ("1", 1.0),
        ("+Inf", 1.0),
    ] {
        add(
            "http_request_duration_seconds_bucket",
            (total * fraction).floor(),
            Histogram,
            &[("le", le)],
            &r,
        );
    }
    let error = tick.is_multiple_of(5);
    let message = if error {
        r#"{"level":"error","message":"Demo request failed: upstream timeout","trace_id":"demo-trace"}"#
    } else {
        r#"{"level":"info","message":"Demo request completed","path":"/api/orders"}"#
    };
    b.logs.push(logs::parse_message(
        message,
        now,
        if error { "stderr" } else { "stdout" },
        r.clone(),
        uuid::Uuid::new_v4().to_string(),
    ));
    if tick.is_multiple_of(10) {
        b.events.push(EventRecord {
            timestamp: now,
            record_id: uuid::Uuid::new_v4().to_string(),
            resource: r,
            event_type: "Normal".into(),
            reason: "Started".into(),
            message: "Demo container started".into(),
            count: 1,
        });
    }
    b
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    pertisk_common::transport::install_crypto();
    let c = Config::load()?;
    c.validate_keys(&[
        "SERVER_URL",
        "INGEST_TOKEN",
        "CA_CERT",
        "TRANSPORT",
        "CLUSTER_ID",
        "NODE_NAME",
        "DATA_DIR",
        "LOG_PATH",
        "PROC_PATH",
        "SYS_PATH",
        "CGROUP_PATH",
        "INTERVAL_SECONDS",
        "SPOOL_MAX_BYTES",
        "SCRAPE_TARGETS",
        "KUBERNETES",
        "DEMO",
        "LOG_SOURCE",
        "LOG_REDACT",
        "LOG_MULTILINE",
        "LOG_MULTILINE_TIMEOUT_SECONDS",
        "GPU_URL",
        "SCRAPE_TIMEOUT_SECONDS",
    ])?;
    let cluster = c.or("CLUSTER_ID", "default");
    let node = c
        .get("NODE_NAME")
        .or_else(sysinfo::System::host_name)
        .unwrap_or_else(|| "localhost".into());
    let data_dir = PathBuf::from(c.or("DATA_DIR", ".data/agent"));
    std::fs::create_dir_all(&data_dir)?;
    let client = TransportClient::new(
        &c.or("SERVER_URL", "https://127.0.0.1:8443"),
        c.require("INGEST_TOKEN")?,
        c.get("CA_CERT").as_deref(),
        &c.or("TRANSPORT", "auto"),
    )?;
    let interval = Duration::from_secs(c.number("INTERVAL_SECONDS", 15)?);
    let mut spool = Spool::open(
        data_dir.join("spool"),
        c.number("SPOOL_MAX_BYTES", 64 * 1024 * 1024)?,
    )?;
    let checkpoint_path = data_dir.join("checkpoints.json");
    let mut checkpoints: logs::LogState = match std::fs::read(&checkpoint_path) {
        Ok(data) => serde_json::from_slice(&data).context("invalid log checkpoint file")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e.into()),
    };
    let resource = Resource {
        cluster_id: cluster.clone(),
        node: node.clone(),
        ..Default::default()
    };
    let mut collector = metrics::Collector::new(
        &c.or("PROC_PATH", "/proc"),
        &c.or("SYS_PATH", "/sys"),
        &c.or("CGROUP_PATH", "/sys/fs/cgroup"),
        resource.clone(),
    );
    let log_path = PathBuf::from(c.or("LOG_PATH", "/var/log/pods"));
    let configured_targets: Vec<ScrapeTarget> = serde_json::from_str(&c.or("SCRAPE_TARGETS", "[]"))
        .context("invalid PERTISK_SCRAPE_TARGETS")?;
    for target in &configured_targets {
        scrape::validate_configured(target).context("invalid PERTISK_SCRAPE_TARGETS")?;
    }
    let log_source = api_logs::SourceMode::parse(&c.or("LOG_SOURCE", "file"))?;
    let log_options = logs::Options {
        redactor: logs::Redactor::parse(&c.or("LOG_REDACT", ""))?,
        multiline: logs::Multiline::parse(&c.or("LOG_MULTILINE", ""))?,
        multiline_timeout_ms: (c.number("LOG_MULTILINE_TIMEOUT_SECONDS", 5)?.min(3600) * 1000)
            as i64,
    };
    let mut tailer = logs::Tailer::new(log_options.clone());
    let gpu_url = c.get("GPU_URL");
    if let Some(url) = &gpu_url {
        scrape::validate_configured(&ScrapeTarget {
            url: url.clone(),
            resource: resource.clone(),
        })
        .context("invalid PERTISK_GPU_URL")?;
    }
    let discovery = if c.flag("KUBERNETES")? {
        Some(
            Discovery::in_cluster()?
                .context("Kubernetes discovery requires an in-cluster agent")?,
        )
    } else {
        None
    };
    if log_source == api_logs::SourceMode::Api && discovery.is_none() && !c.flag("DEMO")? {
        anyhow::bail!("PERTISK_LOG_SOURCE=api requires PERTISK_KUBERNETES=true");
    }
    let scrape_timeout = Duration::from_secs(c.number("SCRAPE_TIMEOUT_SECONDS", 5)?.min(60));
    let scrape_client = reqwest::Client::builder()
        .timeout(scrape_timeout)
        .connect_timeout(scrape_timeout)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let demo = c.flag("DEMO")?;
    let mut pods: Vec<serde_json::Value> = Vec::new();
    let mut tick = 0u64;
    let mut counters = [0.0; 6];
    let mut failures = 0u32;
    let mut next_delivery = Instant::now();
    let mut timer = tokio::time::interval(interval);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = timer.tick() => {},
            _ = shutdown() => {
                tracing::info!("Agent stopped; queued telemetry remains on disk");
                break;
            }
        }
        let mut batches: Vec<Batch> = Vec::new();
        if demo {
            let mut b = demo_batch(&resource, tick, &mut counters);
            for log in &mut b.logs {
                log_options.redactor.apply(log);
            }
            batches.push(b);
        } else {
            let mut discovery_ok = false;
            if let Some(d) = &discovery {
                match d.pods(&node, &cluster).await {
                    Ok(p) => {
                        pods = p;
                        discovery_ok = true;
                    }
                    Err(e) => tracing::warn!("Pod discovery failed: {e:#}"),
                }
            }
            let pod_map: BTreeMap<String, Resource> = pods
                .iter()
                .map(|p| {
                    let r = pod_resource(p, &node, &cluster);
                    (r.pod_uid.clone(), r.clone())
                })
                .collect();

            collector.set_pods(&pods);
            let mut collected = collector.collect();
            let gpu = gpu::collect(&scrape_client, gpu_url.as_deref(), &pods, &resource).await;
            if gpu.is_empty() {
                collected.push(internal_metric(
                    &resource,
                    "node_sensor_available",
                    0.0,
                    MetricType::Gauge,
                    &[("sensor", "gpu")],
                ));
            } else {
                collected.extend(gpu);
            }
            let mut targets = configured_targets.clone();
            targets.extend(discovered_targets(&pods, &node, &cluster));
            collected.extend(scrape::scrape_all(&scrape_client, targets, scrape_timeout).await);
            for chunk in collected.chunks(500) {
                batches.push(Batch {
                    metrics: chunk.to_vec(),
                    ..Default::default()
                });
            }

            // Persist metrics before advancing log checkpoints.
            for b in batches.drain(..) {
                spool.push(&b)?;
            }

            let mut groups = Vec::new();
            if log_source != api_logs::SourceMode::Api {
                match logs::discover_groups(&log_path) {
                    Ok(found) => {
                        groups = found;
                        let present: std::collections::BTreeSet<String> = groups
                            .iter()
                            .map(|g| g.path.to_string_lossy().to_string())
                            .collect();
                        let missing = tailer.retained_missing(&present);
                        let mut returned_to_files = std::collections::BTreeSet::new();
                        let mut unfinished = std::collections::BTreeSet::new();
                        for g in groups.iter().chain(missing.iter()) {
                            let key = g.path.to_string_lossy().to_string();
                            let logical = logs::resource_for(&g.path, &node, &cluster);
                            let api_key = format!("{}/{}", logical.pod_uid, logical.container);
                            let api_cutoff = checkpoints
                                .api
                                .get(&api_key)
                                .and_then(|a| a.timestamp)
                                .map(|t| t / 1_000_000);
                            for _ in 0..8 {
                                match tailer.step(g, checkpoints.files.get(&key), &node, &cluster) {
                                    Ok(mut step) => {
                                        if let Some(cutoff) = api_cutoff {
                                            step.records.retain(|r| r.timestamp > cutoff);
                                        }
                                        for record in &mut step.records {
                                            if let Some(p) = pod_map.get(&record.resource.pod_uid) {
                                                let container = record.resource.container.clone();
                                                record.resource = p.clone();
                                                record.resource.container = container;
                                            }
                                        }
                                        let batch = Batch {
                                            logs: step.records,
                                            ..Default::default()
                                        };
                                        spool.push(&batch)?;
                                        let changed = checkpoints
                                            .files
                                            .get(&key)
                                            .map(|old| {
                                                serde_json::to_vec(old).ok()
                                                    != serde_json::to_vec(&step.checkpoint).ok()
                                            })
                                            .unwrap_or(true);
                                        checkpoints.files.insert(key.clone(), step.checkpoint);
                                        if changed {
                                            save_checkpoints(&checkpoint_path, &checkpoints)?;
                                        }
                                        if api_cutoff.is_some() && !step.more {
                                            returned_to_files.insert(api_key.clone());
                                        }
                                        if !step.more {
                                            unfinished.remove(&key);
                                            break;
                                        }
                                        unfinished.insert(key.clone());
                                    }
                                    Err(e) => {
                                        if is_not_found(&e) {
                                            tracing::debug!(
                                                "Log file {} disappeared during collection",
                                                g.path.display()
                                            );
                                        } else {
                                            tracing::warn!(
                                                "Cannot read log file {}: {e:#}",
                                                g.path.display()
                                            );
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                        let stale: Vec<String> = if log_path.exists() {
                            checkpoints
                                .files
                                .keys()
                                .filter(|k| !present.contains(*k) && !unfinished.contains(*k))
                                .cloned()
                                .collect()
                        } else {
                            Vec::new()
                        };
                        let mut changed = !stale.is_empty();
                        for k in stale {
                            checkpoints.files.remove(&k);
                            tailer.forget(&k);
                        }
                        for k in returned_to_files {
                            changed |= checkpoints.api.remove(&k).is_some();
                        }
                        if changed {
                            save_checkpoints(&checkpoint_path, &checkpoints)?;
                        }
                    }
                    Err(e) => tracing::warn!("Cannot discover log files: {e:#}"),
                }
            }

            if log_source != api_logs::SourceMode::File {
                if let Some(d) = &discovery {
                    let containers = api_logs::containers(&pods, &node, &cluster);
                    let deadline = Instant::now() + Duration::from_secs(30);
                    for container in &containers {
                        if log_source == api_logs::SourceMode::Auto
                            && api_logs::file_available(&groups, container, &node, &cluster)
                        {
                            continue;
                        }
                        if Instant::now() >= deadline {
                            tracing::warn!("Kubernetes API log collection exceeded its time limit");
                            break;
                        }
                        if let Err(e) = collect_api_container(
                            d,
                            container,
                            &mut checkpoints,
                            &checkpoint_path,
                            &mut spool,
                            &log_options,
                            &node,
                            &cluster,
                        )
                        .await
                        {
                            // Spool and checkpoint failures must stop the agent to preserve ordering.
                            if e.downcast_ref::<PersistenceError>().is_some() {
                                return Err(e);
                            }
                            tracing::warn!(
                                "Cannot read Kubernetes logs for {}/{}: {e:#}",
                                container.resource.pod,
                                container.resource.container
                            );
                        }
                    }
                    if discovery_ok {
                        let active: std::collections::BTreeSet<_> =
                            containers.iter().map(|c| c.key.as_str()).collect();
                        let before = checkpoints.api.len();
                        checkpoints.api.retain(|k, _| active.contains(k.as_str()));
                        if before != checkpoints.api.len() {
                            save_checkpoints(&checkpoint_path, &checkpoints)?;
                        }
                    }
                }
            }
        }
        for b in batches {
            spool.push(&b)?;
        }

        let queued = spool.files()?.len();
        let queued_bytes = spool.size()?;
        if tick.is_multiple_of(4) {
            let metrics = vec![
                internal_metric(
                    &resource,
                    "pertisk_agent_spool_dropped_records_total",
                    spool.stats.dropped as f64,
                    MetricType::Counter,
                    &[],
                ),
                internal_metric(
                    &resource,
                    "pertisk_agent_spool_dropped_batches_total",
                    spool.stats.dropped_batches as f64,
                    MetricType::Counter,
                    &[],
                ),
                internal_metric(
                    &resource,
                    "pertisk_agent_spool_bytes",
                    queued_bytes as f64,
                    MetricType::Gauge,
                    &[],
                ),
                internal_metric(
                    &resource,
                    "pertisk_agent_spool_queued_batches",
                    queued as f64,
                    MetricType::Gauge,
                    &[],
                ),
            ];
            let internal = Batch {
                metrics,
                ..Default::default()
            };
            // Avoid evicting telemetry just to record diagnostics.
            let size = serde_json::to_vec(&internal)?.len() as u64;
            if queued_bytes.saturating_add(size) <= spool.max_bytes() {
                spool.push(&internal)?;
            }
        }

        if Instant::now() >= next_delivery {
            let heartbeat = serde_json::json!({
                "cluster_id":cluster,
                "node":node,
                "version":env!("CARGO_PKG_VERSION"),
                "timestamp":now_ms(),
                "dropped":spool.stats.dropped,
                "dropped_batches":spool.stats.dropped_batches,
                "queued":spool.files()?.len(),
                "queued_bytes":spool.size()?
            });
            if let Err(e) = client.post("/api/v1/agents/heartbeat", &heartbeat).await {
                tracing::warn!("Heartbeat failed: {e:#}");
            }
            match spool.flush(&client).await {
                Ok(()) => failures = 0,
                Err(e) => {
                    failures = (failures + 1).min(6);
                    let delay = (1u64 << failures).min(60);
                    next_delivery = Instant::now() + Duration::from_secs(delay);
                    tracing::warn!("Delivery failed; retaining queued data: {e:#}");
                }
            }
        }
        tick += 1;
    }
    Ok(())
}

#[derive(Debug)]
struct PersistenceError(String);

impl std::fmt::Display for PersistenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PersistenceError {}

fn persistence<T>(r: anyhow::Result<T>) -> Result<T> {
    r.map_err(|e| PersistenceError(format!("{e:#}")).into())
}

fn save_checkpoints(path: &std::path::Path, state: &logs::LogState) -> Result<()> {
    write_private(path, &serde_json::to_vec(state)?)
}

fn is_not_found(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .map(|e| e.kind() == std::io::ErrorKind::NotFound)
            .unwrap_or(false)
    })
}

fn internal_metric(
    resource: &Resource,
    name: &str,
    value: f64,
    metric_type: MetricType,
    labels: &[(&str, &str)],
) -> MetricRecord {
    MetricRecord {
        timestamp: now_ms(),
        record_id: uuid::Uuid::new_v4().to_string(),
        resource: resource.clone(),
        name: name.into(),
        metric_type,
        value,
        labels: labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn collect_api_container(
    d: &Discovery,
    c: &api_logs::Container,
    state: &mut logs::LogState,
    path: &std::path::Path,
    spool: &mut Spool,
    options: &logs::Options,
    node: &str,
    cluster: &str,
) -> Result<()> {
    let mut cp = match state.api.get(&c.key) {
        Some(cp) => cp.clone(),
        None => {
            let mut cp = api_logs::ApiCheckpoint {
                container_id: c.container_id.clone(),
                restart_count: c.restart_count,
                ..Default::default()
            };
            // When falling back from files, continue after the last collected file record.
            let last = state
                .files
                .iter()
                .filter(|(file, _)| {
                    let r = logs::resource_for(std::path::Path::new(file), node, cluster);
                    r.pod_uid == c.resource.pod_uid && r.container == c.resource.container
                })
                .map(|(_, cp)| cp.last_timestamp)
                .max()
                .unwrap_or(0);
            if last > 0 {
                cp.timestamp = Some(last.saturating_mul(1_000_000).saturating_add(999_999));
                cp.count = u64::MAX;
            }
            cp
        }
    };

    let restarted = cp.restart_count != c.restart_count
        || (!cp.container_id.is_empty()
            && !c.container_id.is_empty()
            && cp.container_id != c.container_id);
    if restarted {
        for _ in 0..8 {
            match api_logs::fetch(d, c, cp.clone(), true, options).await {
                Ok((records, next)) => {
                    let count = records.len();
                    commit_api(state, path, spool, &c.key, records, next.clone())?;
                    cp = next;
                    if count < 200 {
                        break;
                    }
                }
                Err(e) => {
                    if e.downcast_ref::<PersistenceError>().is_some() {
                        return Err(e);
                    }
                    tracing::debug!("Previous container logs unavailable: {e:#}");
                    break;
                }
            }
        }
        cp = api_logs::ApiCheckpoint {
            container_id: c.container_id.clone(),
            restart_count: c.restart_count,
            ..Default::default()
        };
        commit_api(state, path, spool, &c.key, Vec::new(), cp.clone())?;
    }

    for _ in 0..4 {
        let before = cp.clone();
        let (records, next) = api_logs::fetch(d, c, cp, false, options).await?;
        let count = records.len();
        if next != before || !state.api.contains_key(&c.key) {
            commit_api(state, path, spool, &c.key, records, next.clone())?;
        }
        cp = next;
        if count == 0 || (count < 200 && !options.multiline.enabled()) {
            break;
        }
        if cp == before {
            break;
        }
    }
    Ok(())
}

fn commit_api(
    state: &mut logs::LogState,
    path: &std::path::Path,
    spool: &mut Spool,
    key: &str,
    records: Vec<LogRecord>,
    checkpoint: api_logs::ApiCheckpoint,
) -> Result<()> {
    persistence(spool.push(&Batch {
        logs: records,
        ..Default::default()
    }))?;
    state.api.insert(key.to_string(), checkpoint);
    persistence(save_checkpoints(path, state))
}

async fn shutdown() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("signal handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spool_persists_and_bounds_disk_usage() {
        let dir = std::env::temp_dir().join(format!("pertisk-spool-{}", uuid::Uuid::new_v4()));
        let mut counters = [0.0; 6];
        let b = demo_batch(&Resource::default(), 0, &mut counters);
        let size = serde_json::to_vec(&b).unwrap().len() as u64;
        {
            let mut s = Spool::open(dir.clone(), size * 2 + 100).unwrap();
            s.push(&b).unwrap();
            s.push(&b).unwrap();
            s.push(&b).unwrap();
            assert_eq!(s.files().unwrap().len(), 2);
            assert_eq!(s.stats.dropped, b.len() as u64);
        }
        let s = Spool::open(dir.clone(), size * 2 + 100).unwrap();
        assert_eq!(s.files().unwrap().len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
