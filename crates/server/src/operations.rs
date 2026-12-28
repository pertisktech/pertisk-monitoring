use crate::{auth, queries, ApiError, ApiResult, App};
use axum::{
    extract::{Path, Query as UrlQuery, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use pertisk_alerts::{notify::Notifier, AlertRule, AlertState, Heartbeat, Silence};
use pertisk_common::*;
use pertisk_storage::{analytics::PromQuery, backup, Greptime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Extensions {
    pub greptime_data_dir: Option<PathBuf>,
    pub remote_disk: Option<Arc<crate::disk_monitor::RemoteDisk>>,
    pub backup_dir: PathBuf,
    pub min_free_bytes: u64,
    pub backup_timeout: Duration,
    pub metrics_token: Option<String>,
    pub notifier: Arc<Notifier>,
    pub started: Instant,
    pub stats: Mutex<RequestStats>,
    pub ingested_logs: AtomicU64,
    pub ingested_metrics: AtomicU64,
    pub ingested_events: AtomicU64,
    pub rejected_batches: AtomicU64,
    pub failed_batches: AtomicU64,
    pub expired_records: AtomicU64,
    pub stream_dropped: AtomicU64,
    pub rollup_failures: AtomicU64,
}

impl Extensions {
    pub fn new(data_dir: &FsPath) -> Self {
        Self {
            greptime_data_dir: None,
            remote_disk: None,
            backup_dir: data_dir.join("backups"),
            min_free_bytes: 256 * 1024 * 1024,
            backup_timeout: Duration::from_secs(30),
            metrics_token: None,
            notifier: Arc::new(Notifier::webhook_only(None)),
            started: Instant::now(),
            stats: Mutex::new(RequestStats::default()),
            ingested_logs: AtomicU64::new(0),
            ingested_metrics: AtomicU64::new(0),
            ingested_events: AtomicU64::new(0),
            rejected_batches: AtomicU64::new(0),
            failed_batches: AtomicU64::new(0),
            expired_records: AtomicU64::new(0),
            stream_dropped: AtomicU64::new(0),
            rollup_failures: AtomicU64::new(0),
        }
    }
}

#[derive(Default, Clone, Serialize)]
pub struct RequestStats {
    pub requests: u64,
    pub errors: u64,
    pub queries: u64,
    pub query_duration_seconds: f64,
    pub routes: BTreeMap<String, RouteStats>,
}

#[derive(Default, Clone, Serialize)]
pub struct RouteStats {
    pub requests: u64,
    pub errors: u64,
    pub duration_seconds: f64,
}

impl RequestStats {
    pub fn record(&mut self, route: &str, status: u16, duration: Duration) {
        let seconds = duration.as_secs_f64();
        self.requests += 1;
        if status >= 400 {
            self.errors += 1;
        }
        if route.contains("/metrics/query")
            || route.contains("/metrics/promql")
            || route.contains("/metrics/names")
            || route == "/api/v1/performance"
            || route == "/api/v1/logs/search"
            || route == "/api/v1/logs/context"
            || route == "/api/v1/events"
        {
            self.queries += 1;
            self.query_duration_seconds += seconds;
        }
        let r = self.routes.entry(route.to_string()).or_default();
        r.requests += 1;
        r.duration_seconds += seconds;
        if status >= 400 {
            r.errors += 1;
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Volume {
    pub path: String,
    pub available: bool,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub low_space: bool,
}

#[cfg(unix)]
fn filesystem(path: &FsPath) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // The path and output structure remain valid for the duration of the call.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let size = if s.f_frsize > 0 {
        s.f_frsize as u64
    } else {
        s.f_bsize as u64
    };
    #[allow(clippy::unnecessary_cast)]
    Some((
        (s.f_blocks as u64).saturating_mul(size),
        (s.f_bavail as u64).saturating_mul(size),
    ))
}

#[cfg(not(unix))]
fn filesystem(path: &FsPath) -> Option<(u64, u64)> {
    let path = path.canonicalize().ok()?;
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| (d.total_space(), d.available_space()))
}

pub fn volume(path: &FsPath, minimum: u64) -> Volume {
    let info = filesystem(path);
    Volume {
        path: path.display().to_string(),
        available: info.is_some(),
        total_bytes: info.map(|v| v.0),
        free_bytes: info.map(|v| v.1),
        used_bytes: info.map(|v| v.0.saturating_sub(v.1)),
        low_space: info.map(|v| v.1 < minimum).unwrap_or(false),
    }
}

pub fn check_disk(app: &App) -> ApiResult<()> {
    let server = volume(&app.data_dir, app.ext.min_free_bytes);
    if server.low_space {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "disk_full",
            "server disk space is low",
        ));
    }
    if let Some(db) = database_volume(app) {
        if !db.available {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "disk_unavailable",
                "database disk usage cannot be determined",
            ));
        }
        if db.low_space {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "disk_full",
                "database disk space is low",
            ));
        }
    }
    Ok(())
}

fn database_volume(app: &App) -> Option<Volume> {
    if let Some(path) = &app.ext.greptime_data_dir {
        Some(volume(path, app.ext.min_free_bytes))
    } else {
        app.ext.remote_disk.as_ref().map(|m| m.volume())
    }
}

fn directory_size(path: &FsPath) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(p) {
            for e in entries.flatten() {
                if let Ok(t) = e.file_type() {
                    if t.is_dir() {
                        stack.push(e.path());
                    } else if t.is_file() {
                        total = total.saturating_add(e.metadata().map(|m| m.len()).unwrap_or(0));
                    }
                }
            }
        }
    }
    total
}

pub fn db(app: &App) -> ApiResult<&Greptime> {
    app.storage.greptime().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
            "telemetry storage does not support this operation",
        )
    })
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/v1/metrics/promql", post(promql))
        .route("/api/v1/logs/context", post(log_context))
        .route("/api/v1/storage", get(storage_usage))
        .route("/api/v1/system/stats", get(system_stats))
        .route("/metrics", get(prometheus))
        .route("/api/v1/rollups", get(rollup_status).post(run_rollups))
        .route("/api/v1/backups", get(list_backups).post(create_backup))
        .route("/api/v1/backups/{id}", get(get_backup))
        .route("/api/v1/backups/{id}/verify", post(verify_backup))
        .route("/api/v1/silences", get(list_silences).post(create_silence))
        .route(
            "/api/v1/silences/{id}",
            axum::routing::put(update_silence).delete(delete_silence),
        )
        .route("/api/v1/notifications/channels", get(channels))
        .route("/api/v1/notifications/test", post(test_notification))
        .route("/api/v1/notifications/history", get(notification_history))
        .route("/api/v1/audit", get(audit_log))
}

fn prom_error(e: anyhow::Error) -> ApiError {
    let message = format!("{e:#}");
    if let Some(detail) = message.strip_prefix("GreptimeDB error: ") {
        ApiError::new(StatusCode::BAD_REQUEST, "invalid_promql", detail)
    } else {
        ApiError::storage(e)
    }
}

async fn promql(
    State(app): State<App>,
    h: HeaderMap,
    Json(mut q): Json<PromQuery>,
) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &h)?;
    if !u.unrestricted() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "PromQL queries require unrestricted access",
        ));
    }
    if q.query.trim().is_empty() || q.query.len() > 4096 {
        return Err(ApiError::bad("PromQL query must contain 1 to 4096 bytes"));
    }
    match (q.from, q.to) {
        (Some(from), Some(to)) => {
            if q.time.is_some() {
                return Err(ApiError::bad("use either time or a from/to range"));
            }
            if from <= 0 || from > to {
                return Err(ApiError::bad("invalid PromQL time range"));
            }
            if to - from > 90 * 86_400_000 {
                return Err(ApiError::bad("query time range cannot exceed 90 days"));
            }
            let step = q
                .step_seconds
                .unwrap_or_else(|| (((to - from) / 1000 / 120).max(1)) as u64);
            if step == 0 || ((to - from) as u64 / 1000) / step > 11_000 {
                return Err(ApiError::bad(
                    "PromQL step must be positive and produce at most 11000 points",
                ));
            }
            q.step_seconds = Some(step);
        }
        (None, None) => {
            if q.step_seconds.is_some() {
                return Err(ApiError::bad("step_seconds requires from and to"));
            }
            if q.time.map(|t| t <= 0).unwrap_or(false) {
                return Err(ApiError::bad("invalid PromQL time"));
            }
        }
        _ => return Err(ApiError::bad("from and to must be provided together")),
    }
    let _permit = queries::permit(&app)?;
    let result = db(&app)?.promql(&q).await.map_err(prom_error)?;
    Ok(Json(result))
}

fn default_context() -> usize {
    20
}

#[derive(Deserialize)]
pub struct ContextRequest {
    pub record_id: String,
    pub timestamp: i64,
    #[serde(default)]
    pub cluster_id: Option<String>,
    #[serde(default = "default_context")]
    pub before: usize,
    #[serde(default = "default_context")]
    pub after: usize,
    #[serde(default)]
    pub scope: Option<String>,
}

async fn log_context(
    State(app): State<App>,
    h: HeaderMap,
    Json(c): Json<ContextRequest>,
) -> ApiResult<Json<pertisk_storage::analytics::LogContext>> {
    let u = auth::current(&app, &h)?;
    if c.record_id.is_empty() || c.record_id.len() > 256 || c.timestamp <= 0 {
        return Err(ApiError::bad("record_id and timestamp are required"));
    }
    if c.before > 200 || c.after > 200 {
        return Err(ApiError::bad("before and after must be between 0 and 200"));
    }
    let pod = match c.scope.as_deref() {
        None | Some("container") => false,
        Some("pod") => true,
        _ => return Err(ApiError::bad("scope must be container or pod")),
    };
    let _permit = queries::permit(&app)?;
    let result = db(&app)?
        .log_context(
            c.timestamp,
            &c.record_id,
            c.cluster_id.as_deref(),
            c.before,
            c.after,
            pod,
            &u.scope,
        )
        .await
        .map_err(|e| {
            if e.to_string().starts_with("multiple logs match") {
                ApiError::new(StatusCode::CONFLICT, "ambiguous_log", &e.to_string())
            } else {
                ApiError::storage(e)
            }
        })?;
    result.map(Json).ok_or_else(ApiError::not_found)
}

async fn storage_snapshot(app: &App, detailed: bool) -> Value {
    let server = volume(&app.data_dir, app.ext.min_free_bytes);
    let database_volume = database_volume(app);
    let database = match app.storage.greptime() {
        Some(db) => match db.usage().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("Cannot read storage usage: {e:#}");
                Value::Null
            }
        },
        None => Value::Null,
    };
    let metadata_bytes = std::fs::metadata(app.data_dir.join("metadata.redb"))
        .map(|m| m.len())
        .ok();
    let mut result = json!({
        "server_volume": server,
        "database_volume": database_volume,
        "database": database,
        "metadata_bytes": metadata_bytes,
        "minimum_free_bytes": app.ext.min_free_bytes,
        "retention": {
            "logs_days": app.retention.logs_days,
            "metrics_days": app.retention.metrics_days,
            "events_days": app.retention.events_days,
            "rollups_days": app.storage.greptime().map(|d| d.rollup_days()).unwrap_or(90)
        }
    });
    if detailed {
        let db_dir = app.ext.greptime_data_dir.clone();
        let backup_dir = app.ext.backup_dir.clone();
        if let Ok((db_size, backup_size)) = tokio::task::spawn_blocking(move || {
            (
                db_dir.map(|p| directory_size(&p)),
                directory_size(&backup_dir),
            )
        })
        .await
        {
            result["database_directory_bytes"] = json!(db_size);
            result["backup_directory_bytes"] = json!(backup_size);
        }
    }
    result
}

async fn storage_usage(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Value>> {
    auth::admin(&app, &h)?;
    Ok(Json(storage_snapshot(&app, true).await))
}

fn request_stats(app: &App) -> RequestStats {
    app.ext
        .stats
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

async fn stats_snapshot(app: &App) -> ApiResult<Value> {
    let now = now_ms();
    let agents = app.metadata.list::<Heartbeat>("agents")?;
    let healthy_agents = agents
        .iter()
        .filter(|(_, a)| now - a.timestamp <= 120_000)
        .count();
    let dropped: u64 = agents.iter().map(|(_, a)| a.dropped).sum();
    let queued: u64 = agents.iter().map(|(_, a)| a.queued).sum();
    let uptime = app.ext.started.elapsed().as_secs_f64();
    let ingested = app.ingested.load(Ordering::Relaxed);
    let storage = storage_snapshot(app, false).await;
    let database_healthy = app.storage.health().await.is_ok();
    let rollups = match app.storage.greptime() {
        Some(db) if database_healthy => db.rollup_state().await.ok(),
        _ => None,
    };
    let db_stats = app.storage.greptime().map(|d| {
        json!({
            "requests": d.stats.requests.load(Ordering::Relaxed),
            "errors": d.stats.errors.load(Ordering::Relaxed),
            "retries": d.stats.retries.load(Ordering::Relaxed),
            "duration_seconds": d.stats.duration_micros.load(Ordering::Relaxed) as f64 / 1e6
        })
    });
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_seconds": uptime,
        "database": if database_healthy {"connected"} else {"unavailable"},
        "ingestion": {
            "records": ingested,
            "records_per_second": if uptime > 0.0 { ingested as f64 / uptime } else { 0.0 },
            "logs": app.ext.ingested_logs.load(Ordering::Relaxed),
            "metrics": app.ext.ingested_metrics.load(Ordering::Relaxed),
            "events": app.ext.ingested_events.load(Ordering::Relaxed),
            "rejected_batches": app.ext.rejected_batches.load(Ordering::Relaxed),
            "failed_batches": app.ext.failed_batches.load(Ordering::Relaxed),
            "expired_records": app.ext.expired_records.load(Ordering::Relaxed)
        },
        "http": request_stats(app),
        "storage_requests": db_stats,
        "storage": storage,
        "agents": {
            "total": agents.len(),
            "healthy": healthy_agents,
            "stale": agents.len() - healthy_agents,
            "dropped": dropped,
            "queued": queued
        },
        "live_stream_dropped": app.ext.stream_dropped.load(Ordering::Relaxed),
        "notifications": {
            "sent": app.ext.notifier.sent.load(Ordering::Relaxed),
            "failed": app.ext.notifier.failed.load(Ordering::Relaxed)
        },
        "rollups": rollups,
        "rollup_failures": app.ext.rollup_failures.load(Ordering::Relaxed),
        "backup_in_progress": app.metadata.gate.paused(),
        "capacity": {
            "ingestion_available": app.ingest_limit.available_permits(),
            "queries_available": app.query_limit.available_permits()
        }
    }))
}

async fn system_stats(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Value>> {
    auth::admin(&app, &h)?;
    Ok(Json(stats_snapshot(&app).await?))
}

fn escape_label(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('"', "\\\"")
}

struct Prom(String);
impl Prom {
    fn add(&mut self, name: &str, kind: &str, help: &str, value: impl std::fmt::Display) {
        let _ = writeln!(
            self.0,
            "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {value}"
        );
    }
    fn header(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP {name} {help}\n# TYPE {name} {kind}");
    }
    fn labeled(&mut self, name: &str, labels: &[(&str, &str)], value: impl std::fmt::Display) {
        let labels = labels
            .iter()
            .map(|(k, v)| format!("{k}=\"{}\"", escape_label(v)))
            .collect::<Vec<_>>()
            .join(",");
        let _ = writeln!(self.0, "{name}{{{labels}}} {value}");
    }
}

async fn prometheus(State(app): State<App>, h: HeaderMap) -> ApiResult<Response> {
    let bearer = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let token_ok = match (&app.ext.metrics_token, bearer) {
        (Some(expected), Some(actual)) => auth::equal(expected, actual),
        _ => false,
    };
    if !token_ok {
        auth::admin(&app, &h)?;
    }
    let s = stats_snapshot(&app).await?;
    let mut p = Prom(String::new());
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    p.add(
        "pertisk_uptime_seconds",
        "gauge",
        "Server uptime in seconds.",
        n(&s["uptime_seconds"]),
    );
    p.add(
        "pertisk_database_up",
        "gauge",
        "Whether GreptimeDB is available.",
        u8::from(s["database"] == "connected"),
    );
    p.add(
        "pertisk_ingested_records_total",
        "counter",
        "Telemetry records accepted by the server.",
        app.ingested.load(Ordering::Relaxed),
    );
    p.header(
        "pertisk_ingested_signal_records_total",
        "counter",
        "Accepted telemetry records by signal.",
    );
    for signal in ["logs", "metrics", "events"] {
        p.labeled(
            "pertisk_ingested_signal_records_total",
            &[("signal", signal)],
            n(&s["ingestion"][signal]),
        );
    }
    for (field, name, help) in [
        (
            "rejected_batches",
            "pertisk_ingestion_rejected_batches_total",
            "Ingestion batches rejected by the server.",
        ),
        (
            "failed_batches",
            "pertisk_ingestion_failed_batches_total",
            "Ingestion batches that failed to store.",
        ),
        (
            "expired_records",
            "pertisk_ingestion_expired_records_total",
            "Ingested records discarded because they exceeded retention.",
        ),
    ] {
        p.add(name, "counter", help, n(&s["ingestion"][field]));
    }
    let http = request_stats(&app);
    p.add(
        "pertisk_http_requests_total",
        "counter",
        "HTTP requests handled.",
        http.requests,
    );
    p.add(
        "pertisk_http_errors_total",
        "counter",
        "HTTP requests returning errors.",
        http.errors,
    );
    p.add(
        "pertisk_queries_total",
        "counter",
        "Telemetry query requests.",
        http.queries,
    );
    p.add(
        "pertisk_query_duration_seconds_total",
        "counter",
        "Total time spent on telemetry queries.",
        http.query_duration_seconds,
    );
    p.header(
        "pertisk_http_route_requests_total",
        "counter",
        "HTTP requests by route.",
    );
    for (route, r) in &http.routes {
        p.labeled(
            "pertisk_http_route_requests_total",
            &[("route", route)],
            r.requests,
        );
    }
    p.header(
        "pertisk_http_route_duration_seconds_total",
        "counter",
        "HTTP request duration by route.",
    );
    for (route, r) in &http.routes {
        p.labeled(
            "pertisk_http_route_duration_seconds_total",
            &[("route", route)],
            r.duration_seconds,
        );
    }
    if let Some(d) = app.storage.greptime() {
        p.add(
            "pertisk_storage_requests_total",
            "counter",
            "Requests sent to GreptimeDB.",
            d.stats.requests.load(Ordering::Relaxed),
        );
        p.add(
            "pertisk_storage_errors_total",
            "counter",
            "Failed GreptimeDB operations.",
            d.stats.errors.load(Ordering::Relaxed),
        );
        p.add(
            "pertisk_storage_retries_total",
            "counter",
            "Retried GreptimeDB requests.",
            d.stats.retries.load(Ordering::Relaxed),
        );
    }
    p.header(
        "pertisk_volume_free_bytes",
        "gauge",
        "Free bytes on monitored volumes.",
    );
    for (name, key) in [("server", "server_volume"), ("database", "database_volume")] {
        if let Some(v) = s["storage"][key]["free_bytes"].as_u64() {
            p.labeled("pertisk_volume_free_bytes", &[("volume", name)], v);
        }
    }
    p.header(
        "pertisk_volume_total_bytes",
        "gauge",
        "Total bytes on monitored volumes.",
    );
    for (name, key) in [("server", "server_volume"), ("database", "database_volume")] {
        if let Some(v) = s["storage"][key]["total_bytes"].as_u64() {
            p.labeled("pertisk_volume_total_bytes", &[("volume", name)], v);
        }
    }
    if let Some(v) = s["storage"]["metadata_bytes"].as_u64() {
        p.add(
            "pertisk_metadata_bytes",
            "gauge",
            "Size of the metadata database.",
            v,
        );
    }
    if let Some(tables) = s["storage"]["database"]["tables"].as_array() {
        for (field, name, help) in [
            (
                "rows",
                "pertisk_storage_table_rows",
                "Rows stored in telemetry tables.",
            ),
            (
                "disk_bytes",
                "pertisk_storage_table_disk_bytes",
                "Disk bytes used by telemetry tables.",
            ),
            (
                "memory_bytes",
                "pertisk_storage_table_memory_bytes",
                "Memory bytes used by telemetry tables.",
            ),
        ] {
            p.header(name, "gauge", help);
            for t in tables {
                p.labeled(
                    name,
                    &[("table", t["name"].as_str().unwrap_or(""))],
                    n(&t[field]),
                );
            }
        }
    }
    let now = now_ms();
    let agents = app.metadata.list::<Heartbeat>("agents")?;
    p.header(
        "pertisk_agent_up",
        "gauge",
        "Whether an agent sent a heartbeat in the last two minutes.",
    );
    for (_, a) in &agents {
        p.labeled(
            "pertisk_agent_up",
            &[("cluster_id", &a.cluster_id), ("node", &a.node)],
            u8::from(now - a.timestamp <= 120_000),
        );
    }
    p.header(
        "pertisk_agent_dropped_records_total",
        "counter",
        "Records dropped by agents.",
    );
    for (_, a) in &agents {
        p.labeled(
            "pertisk_agent_dropped_records_total",
            &[("cluster_id", &a.cluster_id), ("node", &a.node)],
            a.dropped,
        );
    }
    p.header(
        "pertisk_agent_queued_records",
        "gauge",
        "Records queued by agents.",
    );
    for (_, a) in &agents {
        p.labeled(
            "pertisk_agent_queued_records",
            &[("cluster_id", &a.cluster_id), ("node", &a.node)],
            a.queued,
        );
    }
    p.add(
        "pertisk_live_stream_dropped_total",
        "counter",
        "Live log events dropped for slow subscribers.",
        app.ext.stream_dropped.load(Ordering::Relaxed),
    );
    p.add(
        "pertisk_notifications_sent_total",
        "counter",
        "Successfully delivered alert notifications.",
        app.ext.notifier.sent.load(Ordering::Relaxed),
    );
    p.add(
        "pertisk_notifications_failed_total",
        "counter",
        "Failed alert notifications.",
        app.ext.notifier.failed.load(Ordering::Relaxed),
    );
    p.add(
        "pertisk_rollup_failures_total",
        "counter",
        "Failed metric rollup jobs.",
        app.ext.rollup_failures.load(Ordering::Relaxed),
    );
    if let Some(end) = s["rollups"]["end"].as_i64() {
        p.add(
            "pertisk_rollup_end_timestamp_seconds",
            "gauge",
            "End of the time range covered by metric rollups.",
            end / 1000,
        );
    }
    p.add(
        "pertisk_backup_in_progress",
        "gauge",
        "Whether writes are paused for a backup.",
        u8::from(app.metadata.gate.paused()),
    );
    Ok((
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        p.0,
    )
        .into_response())
}

async fn rollup_status(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Value>> {
    auth::admin(&app, &h)?;
    let db = db(&app)?;
    let state = db.rollup_state().await.map_err(ApiError::storage)?;
    Ok(Json(json!({
        "start": state.start,
        "end": state.end,
        "updated": state.updated,
        "interval_seconds": 60,
        "retention_days": db.rollup_days()
    })))
}

async fn run_rollups(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Value>> {
    let u = auth::admin(&app, &h)?;
    let state = db(&app)?.run_rollups().await.map_err(ApiError::storage)?;
    auth::audit(&app, &u.username, "run metric rollups")?;
    Ok(Json(json!(state)))
}

async fn create_backup(State(app): State<App>, h: HeaderMap) -> ApiResult<Response> {
    let u = auth::admin(&app, &h)?;
    db(&app)?;
    if app.metadata.gate.paused() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "backup_in_progress",
            "a backup is already in progress",
        ));
    }
    let task_app = app.clone();
    // Complete the backup even if the requesting client disconnects.
    let result = tokio::spawn(async move {
        let db = db(&task_app)?;
        let manifest = backup::create(
            db,
            &task_app.metadata,
            &task_app.ext.backup_dir,
            task_app.ext.backup_timeout,
        )
        .await
        .map_err(|e| {
            if e.to_string().contains("already in progress") {
                ApiError::new(StatusCode::CONFLICT, "backup_in_progress", &e.to_string())
            } else {
                ApiError::internal(e)
            }
        })?;
        auth::audit(
            &task_app,
            &u.username,
            &format!("create backup {}", manifest.id),
        )?;
        Ok::<_, ApiError>(manifest)
    })
    .await
    .map_err(|e| ApiError::internal(e.into()))??;
    Ok((StatusCode::CREATED, Json(result)).into_response())
}

async fn list_backups(
    State(app): State<App>,
    h: HeaderMap,
) -> ApiResult<Json<Vec<backup::Manifest>>> {
    auth::admin(&app, &h)?;
    Ok(Json(backup::list(&app.ext.backup_dir)?))
}

fn backup_path(app: &App, id: &str) -> ApiResult<PathBuf> {
    if !backup::valid_id(id) {
        return Err(ApiError::not_found());
    }
    let p = app.ext.backup_dir.join(id);
    if !p.join("manifest.json").is_file() {
        return Err(ApiError::not_found());
    }
    Ok(p)
}

async fn get_backup(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<backup::Manifest>> {
    auth::admin(&app, &h)?;
    Ok(Json(backup::read_manifest(&backup_path(&app, &id)?)?))
}

async fn verify_backup(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let u = auth::admin(&app, &h)?;
    let path = backup_path(&app, &id)?;
    let result = tokio::task::spawn_blocking(move || backup::verify(&path))
        .await
        .map_err(|e| ApiError::internal(e.into()))?;
    auth::audit(&app, &u.username, &format!("verify backup {id}"))?;
    match result {
        Ok(_) => Ok(Json(json!({"id":id,"valid":true}))),
        Err(e) => Ok(Json(json!({"id":id,"valid":false,"error":e.to_string()}))),
    }
}

fn alert_reader(app: &App, h: &HeaderMap) -> ApiResult<auth::User> {
    let u = auth::current(app, h)?;
    if !u.unrestricted() {
        return Err(ApiError::forbidden());
    }
    Ok(u)
}

fn validate_silence(app: &App, s: &mut Silence, creating: bool) -> ApiResult<()> {
    let now = now_ms();
    if s.starts_at == 0 {
        s.starts_at = now;
    }
    if s.starts_at < 0 || s.ends_at <= s.starts_at {
        return Err(ApiError::bad("silence end must be after its start"));
    }
    if creating && s.ends_at <= now {
        return Err(ApiError::bad("silence end must be in the future"));
    }
    if s.ends_at.saturating_sub(s.starts_at) > 365 * 86_400_000 {
        return Err(ApiError::bad("silence cannot exceed 365 days"));
    }
    if s.comment.len() > 1000 {
        return Err(ApiError::bad("silence comment is too long"));
    }
    if let Some(id) = &s.rule_id {
        if app.metadata.get::<AlertRule>("alert_rules", id)?.is_none() {
            return Err(ApiError::bad("silence refers to an unknown alert rule"));
        }
    }
    Ok(())
}

async fn list_silences(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Vec<Silence>>> {
    alert_reader(&app, &h)?;
    Ok(Json(
        app.metadata
            .list::<Silence>("silences")?
            .into_iter()
            .map(|(_, s)| s)
            .collect(),
    ))
}

async fn create_silence(
    State(app): State<App>,
    h: HeaderMap,
    Json(mut s): Json<Silence>,
) -> ApiResult<Json<Silence>> {
    let u = auth::admin(&app, &h)?;
    validate_silence(&app, &mut s, true)?;
    s.id = uuid::Uuid::new_v4().to_string();
    s.created_by = u.username.clone();
    s.created_at = now_ms();
    app.metadata.put("silences", &s.id, &s)?;
    auth::audit(&app, &u.username, &format!("create silence {}", s.id))?;
    Ok(Json(s))
}

async fn update_silence(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(mut s): Json<Silence>,
) -> ApiResult<Json<Silence>> {
    let u = auth::admin(&app, &h)?;
    let old: Silence = app
        .metadata
        .get("silences", &id)?
        .ok_or_else(ApiError::not_found)?;
    validate_silence(&app, &mut s, false)?;
    s.id = id;
    s.created_by = old.created_by;
    s.created_at = old.created_at;
    app.metadata.put("silences", &s.id, &s)?;
    auth::audit(&app, &u.username, &format!("update silence {}", s.id))?;
    Ok(Json(s))
}

async fn delete_silence(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let u = auth::admin(&app, &h)?;
    if !app.metadata.delete("silences", &id)? {
        return Err(ApiError::not_found());
    }
    auth::audit(&app, &u.username, &format!("delete silence {id}"))?;
    Ok(Json(json!({"ok":true})))
}

async fn channels(
    State(app): State<App>,
    h: HeaderMap,
) -> ApiResult<Json<Vec<pertisk_alerts::notify::ChannelInfo>>> {
    auth::admin(&app, &h)?;
    Ok(Json(app.ext.notifier.channels()))
}

#[derive(Deserialize)]
struct TestNotification {
    channel: String,
}

async fn test_notification(
    State(app): State<App>,
    h: HeaderMap,
    Json(t): Json<TestNotification>,
) -> ApiResult<Json<pertisk_alerts::notify::Delivery>> {
    let u = auth::admin(&app, &h)?;
    if !matches!(t.channel.as_str(), "webhook" | "slack" | "email") {
        return Err(ApiError::bad("unknown notification channel"));
    }
    if !app.ext.notifier.configured(&t.channel) {
        return Err(ApiError::bad("notification channel is not configured"));
    }
    let now = now_ms();
    let state = AlertState {
        rule_id: "test".into(),
        name: "Pertisk test notification".into(),
        status: "test".into(),
        severity: "info".into(),
        value: None,
        since: now,
        updated: now,
        notified: false,
    };
    let delivery = app.ext.notifier.send(&t.channel, &state).await;
    app.ext.notifier.record(&app.metadata, &state, &delivery)?;
    auth::audit(
        &app,
        &u.username,
        &format!("test notification {}", t.channel),
    )?;
    Ok(Json(delivery))
}

async fn notification_history(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Vec<Value>>> {
    auth::admin(&app, &h)?;
    Ok(Json(
        app.metadata
            .list::<Value>("notification_history")?
            .into_iter()
            .rev()
            .take(200)
            .map(|(_, v)| v)
            .collect(),
    ))
}

#[derive(Deserialize)]
struct AuditQuery {
    limit: Option<usize>,
    user: Option<String>,
    before: Option<String>,
}

async fn audit_log(
    State(app): State<App>,
    h: HeaderMap,
    UrlQuery(q): UrlQuery<AuditQuery>,
) -> ApiResult<Json<Value>> {
    auth::admin(&app, &h)?;
    let limit = q.limit.unwrap_or(100);
    if limit == 0 || limit > 1000 {
        return Err(ApiError::bad("limit must be between 1 and 1000"));
    }
    let mut items = Vec::new();
    let mut next = None;
    for (key, mut value) in app.metadata.list::<Value>("audit")?.into_iter().rev() {
        if q.before.as_ref().map(|b| key >= *b).unwrap_or(false) {
            continue;
        }
        if q.user
            .as_ref()
            .map(|u| value["user"].as_str() != Some(u.as_str()))
            .unwrap_or(false)
        {
            continue;
        }
        if items.len() == limit {
            next = items
                .last()
                .and_then(|v: &Value| v.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            break;
        }
        value["id"] = json!(key);
        items.push(value);
    }
    Ok(Json(json!({"items":items,"next_cursor":next})))
}
