pub mod analytics;
pub mod backup;
pub mod gate;

use anyhow::{anyhow, bail, ensure, Context, Result};
use pertisk_common::*;
use redb::{Database, ReadableTable, TableDefinition};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};
use std::{
    future::Future,
    path::Path,
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const META: TableDefinition<&str, &str> = TableDefinition::new("metadata");

pub struct Metadata {
    db: Database,
    pub gate: Arc<gate::WriteGate>,
}

impl Metadata {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::create(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        let tx = db.begin_write()?;
        {
            let mut t = tx.open_table(META)?;
            let version = t.get("_schema/version")?.map(|v| v.value().to_string());
            match version.as_deref() {
                None => {
                    t.insert("_schema/version", "1")?;
                }
                Some("1") => {}
                Some(v) => bail!("unsupported metadata schema version: {v}"),
            }
        }
        tx.commit()?;
        Ok(Self {
            db,
            gate: Arc::new(gate::WriteGate::default()),
        })
    }

    pub fn get<T: DeserializeOwned>(&self, collection: &str, key: &str) -> Result<Option<T>> {
        let tx = self.db.begin_read()?;
        let t = tx.open_table(META)?;
        let k = format!("{collection}/{key}");
        let value = t.get(k.as_str())?.map(|v| v.value().to_string());
        value.map(|v| Ok(serde_json::from_str(&v)?)).transpose()
    }

    pub fn put<T: Serialize>(&self, collection: &str, key: &str, value: &T) -> Result<()> {
        let _guard = self.gate.enter_sync();
        let tx = self.db.begin_write()?;
        {
            let mut t = tx.open_table(META)?;
            t.insert(
                format!("{collection}/{key}").as_str(),
                serde_json::to_string(value)?.as_str(),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn insert_new<T: Serialize>(&self, collection: &str, key: &str, value: &T) -> Result<bool> {
        let _guard = self.gate.enter_sync();
        let tx = self.db.begin_write()?;
        let k = format!("{collection}/{key}");
        {
            let mut t = tx.open_table(META)?;
            if t.get(k.as_str())?.is_some() {
                return Ok(false);
            }
            t.insert(k.as_str(), serde_json::to_string(value)?.as_str())?;
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn delete(&self, collection: &str, key: &str) -> Result<bool> {
        let _guard = self.gate.enter_sync();
        let tx = self.db.begin_write()?;
        let existed;
        {
            let mut t = tx.open_table(META)?;
            existed = t.remove(format!("{collection}/{key}").as_str())?.is_some();
        }
        tx.commit()?;
        Ok(existed)
    }

    pub fn list<T: DeserializeOwned>(&self, collection: &str) -> Result<Vec<(String, T)>> {
        let tx = self.db.begin_read()?;
        let t = tx.open_table(META)?;
        let prefix = format!("{collection}/");
        let mut out = Vec::new();
        for item in t.range(prefix.as_str()..)? {
            let (k, v) = item?;
            let Some(key) = k.value().strip_prefix(&prefix) else {
                break;
            };
            out.push((key.to_string(), serde_json::from_str(v.value())?));
        }
        Ok(out)
    }

    pub fn replace<T: Serialize>(&self, collection: &str, items: &[(String, T)]) -> Result<()> {
        let _guard = self.gate.enter_sync();
        let tx = self.db.begin_write()?;
        {
            let mut t = tx.open_table(META)?;
            let prefix = format!("{collection}/");
            t.retain(|k, _| !k.starts_with(&prefix))?;
            for (k, v) in items {
                t.insert(
                    format!("{collection}/{k}").as_str(),
                    serde_json::to_string(v)?.as_str(),
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn count(&self, collection: &str) -> Result<usize> {
        Ok(self.list::<Value>(collection)?.len())
    }

    pub fn snapshot(&self) -> Result<std::collections::BTreeMap<String, Value>> {
        let tx = self.db.begin_read()?;
        let t = tx.open_table(META)?;
        let mut out = std::collections::BTreeMap::new();
        for item in t.iter()? {
            let (k, v) = item?;
            let value = if k.value() == "_schema/version" {
                Value::String(v.value().to_string())
            } else {
                serde_json::from_str(v.value())?
            };
            out.insert(k.value().to_string(), value);
        }
        Ok(out)
    }

    pub fn restore_snapshot(&self, data: &std::collections::BTreeMap<String, Value>) -> Result<()> {
        ensure!(
            data.get("_schema/version") == Some(&Value::String("1".into())),
            "unsupported or missing metadata schema version in backup"
        );
        let tx = self.db.begin_write()?;
        {
            let mut t = tx.open_table(META)?;
            t.retain(|_, _| false)?;
            for (k, v) in data {
                if k == "_schema/version" {
                    t.insert(k.as_str(), "1")?;
                } else {
                    t.insert(k.as_str(), serde_json::to_string(v)?.as_str())?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Scope {
    pub cluster_id: Option<String>,
    pub namespace: Option<String>,
}

impl Scope {
    pub fn allows(&self, r: &Resource) -> bool {
        self.cluster_id
            .as_ref()
            .map(|c| c == &r.cluster_id)
            .unwrap_or(true)
            && self
                .namespace
                .as_ref()
                .map(|n| n == &r.namespace)
                .unwrap_or(true)
    }
}

pub type StorageFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Logs,
    Metrics,
    Events,
}

impl Signal {
    fn table(self) -> &'static str {
        match self {
            Self::Logs => "pertisk_logs",
            Self::Metrics => "pertisk_metrics",
            Self::Events => "pertisk_events",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<Cursor>,
}

pub trait TelemetryStore: Send + Sync {
    fn write<'a>(&'a self, batch: &'a Batch) -> StorageFuture<'a, ()>;
    fn query<'a>(
        &'a self,
        signal: Signal,
        query: &'a Query,
        scope: &'a Scope,
    ) -> StorageFuture<'a, Page<Value>>;
    fn metric_names<'a>(
        &'a self,
        query: &'a Query,
        scope: &'a Scope,
    ) -> StorageFuture<'a, Vec<String>>;
    fn health(&self) -> StorageFuture<'_, ()>;

    fn greptime(&self) -> Option<&Greptime> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct Retention {
    pub logs_days: u64,
    pub metrics_days: u64,
    pub events_days: u64,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            logs_days: 7,
            metrics_days: 15,
            events_days: 14,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StorageOptions {
    pub retries: u32,
    pub timeout_seconds: u64,
    pub rollup_days: u64,
}

impl Default for StorageOptions {
    fn default() -> Self {
        Self {
            retries: 3,
            timeout_seconds: 20,
            rollup_days: 90,
        }
    }
}

#[derive(Default)]
pub struct StorageStats {
    pub requests: AtomicU64,
    pub errors: AtomicU64,
    pub retries: AtomicU64,
    pub duration_micros: AtomicU64,
}

pub struct Greptime {
    client: reqwest::Client,
    url: String,
    base_url: String,
    auth: Option<(String, String)>,
    retention: Retention,
    initialized: AtomicBool,
    init_lock: tokio::sync::Mutex<()>,
    options: StorageOptions,
    pub stats: StorageStats,
    gate: OnceLock<Arc<gate::WriteGate>>,
    default_gate: Arc<gate::WriteGate>,
    pub(crate) rollup_lock: tokio::sync::Mutex<()>,
    prom_backfilled: AtomicBool,
    prom_lock: tokio::sync::Mutex<()>,
    rollup_intent: std::sync::atomic::AtomicI64,
    read_limit: tokio::sync::Semaphore,
}

fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

impl Greptime {
    pub fn new(url: &str, auth: Option<(String, String)>, retention: Retention) -> Result<Self> {
        Self::with_options(url, auth, retention, StorageOptions::default())
    }

    pub fn with_options(
        url: &str,
        auth: Option<(String, String)>,
        retention: Retention,
        options: StorageOptions,
    ) -> Result<Self> {
        let parsed = reqwest::Url::parse(url).context("invalid GreptimeDB URL")?;
        ensure!(
            matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some(),
            "GreptimeDB URL must be an HTTP or HTTPS URL"
        );
        ensure!(
            options.timeout_seconds > 0,
            "GreptimeDB timeout must be greater than zero"
        );
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(options.timeout_seconds))
                .connect_timeout(Duration::from_secs(options.timeout_seconds.min(5)))
                .pool_idle_timeout(Duration::from_secs(90))
                .pool_max_idle_per_host(16)
                .tcp_keepalive(Duration::from_secs(60))
                .build()?,
            url: format!("{}/v1/sql", url.trim_end_matches('/')),
            base_url: url.trim_end_matches('/').to_string(),
            auth,
            retention,
            initialized: AtomicBool::new(false),
            init_lock: tokio::sync::Mutex::new(()),
            options,
            stats: StorageStats::default(),
            gate: OnceLock::new(),
            default_gate: Arc::new(gate::WriteGate::default()),
            rollup_lock: tokio::sync::Mutex::new(()),
            prom_backfilled: AtomicBool::new(false),
            prom_lock: tokio::sync::Mutex::new(()),
            rollup_intent: std::sync::atomic::AtomicI64::new(0),
            read_limit: tokio::sync::Semaphore::new(4),
        })
    }

    pub fn attach_gate(&self, gate: Arc<gate::WriteGate>) {
        let _ = self.gate.set(gate);
    }

    pub fn gate(&self) -> &Arc<gate::WriteGate> {
        self.gate.get().unwrap_or(&self.default_gate)
    }

    pub fn retention(&self) -> &Retention {
        &self.retention
    }

    pub fn rollup_days(&self) -> u64 {
        self.options.rollup_days
    }

    pub async fn sql(&self, sql: &str) -> Result<Vec<Vec<Value>>> {
        let start = sql.trim_start().as_bytes();
        let read = start
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"SELECT"))
            || start
                .get(..4)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"WITH"));
        let value = if read {
            // Limit concurrent scans so dashboard pages can load several charts together.
            let mut attempt = 0;
            loop {
                // Retry a query that ran out of scan memory without other concurrent reads.
                let permits = if attempt == 0 { 1 } else { 4 };
                let result = {
                    let _permit = self
                        .read_limit
                        .acquire_many(permits)
                        .await
                        .map_err(|_| anyhow!("database read queue is closed"))?;
                    self.send_retry(&self.url, &[("sql", sql.to_string())], true)
                        .await
                };
                match result {
                    Err(error)
                        if attempt < 4
                            && format!("{error:#}").contains("Exceeded memory limit:") =>
                    {
                        tokio::time::sleep(Duration::from_millis(100 * (1 << attempt))).await;
                        attempt += 1;
                    }
                    result => break result?,
                }
            }
        } else {
            self.send_retry(&self.url, &[("sql", sql.to_string())], true)
                .await?
        };
        let output = value
            .get("output")
            .and_then(Value::as_array)
            .context("GreptimeDB response has no output")?;
        Ok(output
            .first()
            .and_then(|o| o.get("records"))
            .and_then(|r| r.get("rows"))
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(|r| r.as_array().cloned()).collect())
            .unwrap_or_default())
    }

    async fn send_retry(&self, url: &str, form: &[(&str, String)], sql: bool) -> Result<Value> {
        let started = std::time::Instant::now();
        let result = self.send_attempts(url, form, sql).await;
        self.stats
            .duration_micros
            .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        if result.is_err() {
            self.stats.errors.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    async fn send_attempts(&self, url: &str, form: &[(&str, String)], sql: bool) -> Result<Value> {
        let mut attempt = 0;
        loop {
            self.stats.requests.fetch_add(1, Ordering::Relaxed);
            let mut req = self.client.post(url).form(form);
            if let Some((user, password)) = &self.auth {
                req = req.basic_auth(user, Some(password));
            }
            let (error, transient) = match req.send().await {
                Err(e) => {
                    let transient = !e.is_builder();
                    (
                        anyhow!(e.without_url()).context("GreptimeDB is unavailable"),
                        transient,
                    )
                }
                Ok(response) => {
                    let status = response.status();
                    let retry_status = matches!(status.as_u16(), 408 | 429 | 502 | 503 | 504);
                    match response.text().await {
                        Err(e) => (
                            anyhow!(e.without_url()).context("cannot read GreptimeDB response"),
                            true,
                        ),
                        Ok(text) => match serde_json::from_str::<Value>(&text) {
                            Ok(value) => {
                                if status.is_success()
                                    && value.get("error").is_none()
                                    && (sql
                                        || value.get("status").and_then(Value::as_str)
                                            != Some("error"))
                                {
                                    return Ok(value);
                                }
                                let message = value
                                    .get("error")
                                    .and_then(Value::as_str)
                                    .unwrap_or(&text)
                                    .to_string();
                                let lower = message.to_ascii_lowercase();
                                let transient = retry_status
                                    || (status.is_server_error()
                                        && (lower.contains("temporarily unavailable")
                                            || lower.contains("too many requests")
                                            || lower.contains("overloaded")
                                            || lower.contains("try again")));
                                (anyhow!("GreptimeDB error: {message}"), transient)
                            }
                            Err(_) => (
                                anyhow!("GreptimeDB returned an invalid response ({status})"),
                                retry_status || status.is_server_error(),
                            ),
                        },
                    }
                }
            };
            if !transient || attempt >= self.options.retries {
                return Err(error);
            }
            self.stats.retries.fetch_add(1, Ordering::Relaxed);
            let delay = 100u64.saturating_mul(1u64 << attempt.min(6)).min(2000);
            tracing::warn!(
                attempt = attempt + 1,
                "Retrying GreptimeDB request: {error:#}"
            );
            tokio::time::sleep(Duration::from_millis(delay)).await;
            attempt += 1;
        }
    }

    pub async fn init(&self) -> Result<()> {
        if self.initialized.load(Ordering::Acquire) {
            return Ok(());
        }
        let _guard = self.init_lock.lock().await;
        if self.initialized.load(Ordering::Acquire) {
            return Ok(());
        }
        for (signal, days) in [
            (Signal::Logs, self.retention.logs_days),
            (Signal::Metrics, self.retention.metrics_days),
            (Signal::Events, self.retention.events_days),
        ] {
            let body_index = if signal == Signal::Logs {
                "FULLTEXT INDEX"
            } else {
                ""
            };
            let sql = format!(
                "CREATE TABLE IF NOT EXISTS {} (
                    ts TIMESTAMP(3) TIME INDEX,
                    cluster_id STRING,
                    namespace STRING,
                    node STRING INVERTED INDEX,
                    pod STRING,
                    record_id STRING,
                    metric_name STRING,
                    severity STRING,
                    body STRING {body_index},
                    metric_value DOUBLE,
                    payload STRING,
                    PRIMARY KEY(cluster_id, namespace, record_id)
                ) WITH ('ttl'='{days}d')",
                signal.table()
            );
            self.sql(&sql).await?;
            if signal == Signal::Metrics {
                self.sql("ALTER TABLE pertisk_metrics ADD COLUMN IF NOT EXISTS series STRING")
                    .await?;
            }
            self.sql(&format!(
                "ALTER TABLE {} SET 'ttl'='{days}d'",
                signal.table()
            ))
            .await?;
        }
        self.sql(&format!(
            "CREATE TABLE IF NOT EXISTS pertisk_prom_metrics (
                ts TIMESTAMP(3) TIME INDEX,
                cluster_id STRING,
                namespace STRING,
                node STRING,
                pod STRING,
                pod_uid STRING,
                container STRING,
                metric_name STRING,
                labels STRING,
                metric_type STRING,
                le STRING,
                metric_value DOUBLE,
                PRIMARY KEY(cluster_id, namespace, node, pod, pod_uid, container, metric_name, labels, metric_type, le)
            ) WITH ('ttl'='{}d')",
            self.retention.metrics_days
        ))
        .await?;
        self.sql(&format!(
            "ALTER TABLE pertisk_prom_metrics SET 'ttl'='{}d'",
            self.retention.metrics_days
        ))
        .await?;
        self.sql(&format!(
            "CREATE TABLE IF NOT EXISTS pertisk_metrics_1m (
                ts TIMESTAMP(3) TIME INDEX,
                series STRING,
                cluster_id STRING,
                namespace STRING,
                node STRING,
                pod STRING,
                metric_name STRING,
                severity STRING,
                body STRING,
                sample_count BIGINT,
                sum_value DOUBLE,
                min_metric DOUBLE,
                max_metric DOUBLE,
                first_metric DOUBLE,
                last_metric DOUBLE,
                first_ts BIGINT,
                last_ts BIGINT,
                first_id STRING,
                last_id STRING,
                delta_sum DOUBLE,
                duration_sum DOUBLE,
                rate_sum DOUBLE,
                rate_count BIGINT,
                payload STRING,
                PRIMARY KEY(series, cluster_id, namespace)
            ) WITH ('ttl'='{}d')",
            self.options.rollup_days
        ))
        .await?;
        self.sql(&format!(
            "ALTER TABLE pertisk_metrics_1m SET 'ttl'='{}d'",
            self.options.rollup_days
        ))
        .await?;
        self.sql(
            "CREATE TABLE IF NOT EXISTS pertisk_storage_state (
                ts TIMESTAMP(3) TIME INDEX,
                state_key STRING,
                state_value STRING,
                PRIMARY KEY(state_key)
            )",
        )
        .await?;
        if let Err(error) = self.backfill_metric_series().await {
            tracing::warn!("Could not backfill metric series identifiers: {error:#}");
        }
        self.initialized.store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) async fn insert_rows(
        &self,
        table: &str,
        columns: &str,
        rows: Vec<String>,
    ) -> Result<()> {
        let prefix = format!("INSERT INTO {table} ({columns}) VALUES ");
        let mut chunk = String::new();
        let mut count = 0;
        for row in rows {
            if !chunk.is_empty() && (chunk.len() + row.len() > 512 * 1024 || count >= 200) {
                self.sql(&(prefix.clone() + &chunk)).await?;
                chunk.clear();
                count = 0;
            }
            if !chunk.is_empty() {
                chunk.push(',');
            }
            chunk.push_str(&row);
            count += 1;
        }
        if !chunk.is_empty() {
            self.sql(&(prefix + &chunk)).await?;
        }
        Ok(())
    }

    async fn insert(&self, signal: Signal, rows: Vec<String>) -> Result<()> {
        let mut chunk = String::new();
        let prefix = format!(
            "INSERT INTO {} (ts, cluster_id, namespace, node, pod, record_id, metric_name, severity, body, metric_value, payload) VALUES ",
            signal.table()
        );
        let mut count = 0;
        for row in rows {
            if !chunk.is_empty() && (chunk.len() + row.len() > 512 * 1024 || count >= 200) {
                self.sql(&(prefix.clone() + &chunk)).await?;
                chunk.clear();
                count = 0;
            }
            if !chunk.is_empty() {
                chunk.push(',');
            }
            chunk.push_str(&row);
            count += 1;
        }
        if !chunk.is_empty() {
            self.sql(&(prefix + &chunk)).await?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn row<T: Serialize>(
    ts: i64,
    id: &str,
    r: &Resource,
    name: &str,
    severity: &str,
    body: &str,
    value: f64,
    record: &T,
) -> Result<String> {
    Ok(format!(
        "({ts}, {}, {}, {}, {}, {}, {}, {}, {}, {value}, {})",
        lit(&r.cluster_id),
        lit(&r.namespace),
        lit(&r.node),
        lit(&r.pod),
        lit(id),
        lit(name),
        lit(severity),
        lit(body),
        lit(&serde_json::to_string(record)?)
    ))
}

pub fn validate_query(q: &Query) -> Result<(i64, i64)> {
    let to = q.to.unwrap_or_else(|| now_ms() + 60_000);
    let from = q.from.unwrap_or(to - 3_600_000);
    ensure!(from <= to, "query start must be before query end");
    ensure!(
        to - from <= 90 * 24 * 3600 * 1000,
        "query time range cannot exceed 90 days"
    );
    ensure!(
        q.limit.unwrap_or(100) > 0 && q.limit.unwrap_or(100) <= 20000,
        "query limit must be between 1 and 20000"
    );
    Ok((from, to))
}

fn where_clause(q: &Query, scope: &Scope) -> Result<String> {
    let (from, to) = validate_query(q)?;
    let filters = filter_clause(q, scope);
    let mut c = format!("ts >= {from} AND ts <= {to}");
    if !filters.is_empty() {
        c.push_str(" AND ");
        c.push_str(&filters);
    }
    Ok(c)
}

fn filter_clause(q: &Query, scope: &Scope) -> String {
    let mut c = Vec::new();
    for (col, val) in [
        ("cluster_id", &scope.cluster_id),
        ("namespace", &scope.namespace),
        ("cluster_id", &q.cluster_id),
        ("namespace", &q.namespace),
        ("node", &q.node),
        ("pod", &q.pod),
        ("severity", &q.severity),
        ("metric_name", &q.name),
    ] {
        if let Some(v) = val {
            c.push(format!("{col} = {}", lit(v)));
        }
    }
    if let Some(s) = q.search.as_ref().filter(|s| !s.is_empty()) {
        c.push(format!(
            "strpos(lower(body), {}) > 0",
            lit(&s.to_lowercase())
        ));
    }
    c.join(" AND ")
}

impl TelemetryStore for Greptime {
    fn write<'a>(&'a self, batch: &'a Batch) -> StorageFuture<'a, ()> {
        Box::pin(async move {
            let _guard = self.gate().enter().await;
            self.init().await?;
            let now = now_ms();
            let expired = |ts: i64, days: u64| ts < now - (days as i64) * 86_400_000;
            let mut logs = vec![];
            let mut metrics = vec![];
            let mut events = vec![];
            for l in &batch.logs {
                if !expired(l.timestamp, self.retention.logs_days) {
                    logs.push(row(
                        l.timestamp,
                        &l.record_id,
                        &l.resource,
                        "",
                        &l.severity,
                        &l.message,
                        0.0,
                        l,
                    )?);
                }
            }
            for m in &batch.metrics {
                if !expired(m.timestamp, self.retention.metrics_days) {
                    let mut encoded = row(
                        m.timestamp,
                        &m.record_id,
                        &m.resource,
                        &m.name,
                        "",
                        &m.name,
                        m.value,
                        m,
                    )?;
                    encoded.pop();
                    encoded.push_str(&format!(", {})", lit(&analytics::metric_series(m)?)));
                    metrics.push(encoded);
                }
            }
            for e in &batch.events {
                if !expired(e.timestamp, self.retention.events_days) {
                    events.push(row(
                        e.timestamp,
                        &e.record_id,
                        &e.resource,
                        &e.reason,
                        &e.event_type,
                        &e.message,
                        0.0,
                        e,
                    )?);
                }
            }
            let retained: Vec<&MetricRecord> = batch
                .metrics
                .iter()
                .filter(|m| !expired(m.timestamp, self.retention.metrics_days))
                .collect();
            let mut prom = Vec::with_capacity(retained.len());
            for m in &retained {
                let metric_type = match m.metric_type {
                    MetricType::Gauge => "gauge",
                    MetricType::Counter => "counter",
                    MetricType::Histogram => "histogram",
                };
                let r = &m.resource;
                prom.push(format!(
                    "({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
                    m.timestamp,
                    lit(&r.cluster_id),
                    lit(&r.namespace),
                    lit(&r.node),
                    lit(&r.pod),
                    lit(&r.pod_uid),
                    lit(&r.container),
                    lit(&m.name),
                    lit(&serde_json::to_string(&m.labels)?),
                    lit(metric_type),
                    lit(m.labels.get("le").map(String::as_str).unwrap_or("")),
                    m.value
                ));
            }
            let minutes: std::collections::BTreeSet<i64> = retained
                .iter()
                .map(|m| m.timestamp.div_euclid(60_000) * 60_000)
                .collect();
            self.mark_late_rollups(&minutes).await?;
            self.insert(Signal::Logs, logs).await?;
            self.insert_rows(
                "pertisk_metrics",
                "ts, cluster_id, namespace, node, pod, record_id, metric_name, severity, body, metric_value, payload, series",
                metrics,
            )
            .await?;
            self.mark_late_rollups(&minutes).await?;
            self.insert_rows("pertisk_prom_metrics", analytics::PROM_COLUMNS, prom)
                .await?;
            self.insert(Signal::Events, events).await?;
            Ok(())
        })
    }

    fn greptime(&self) -> Option<&Greptime> {
        Some(self)
    }

    fn query<'a>(
        &'a self,
        signal: Signal,
        q: &'a Query,
        scope: &'a Scope,
    ) -> StorageFuture<'a, Page<Value>> {
        Box::pin(async move {
            self.init().await?;
            let mut condition = where_clause(q, scope)?;
            if let Some(c) = &q.cursor {
                condition.push_str(&format!(
                    " AND (ts < {} OR (ts = {} AND record_id < {}))",
                    c.timestamp,
                    c.timestamp,
                    lit(&c.record_id)
                ));
            }
            let limit = q.limit.unwrap_or(100);
            let sql = format!(
                "SELECT ts, record_id, payload FROM {} WHERE {condition} ORDER BY ts DESC, record_id DESC LIMIT {}",
                signal.table(),
                limit + 1
            );
            let mut rows = self.sql(&sql).await?;
            let more = rows.len() > limit;
            rows.truncate(limit);
            let mut items = Vec::with_capacity(rows.len());
            for r in &rows {
                let payload = r
                    .get(2)
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("invalid stored record"))?;
                items.push(serde_json::from_str(payload)?);
            }
            let next_cursor = if more {
                rows.last().map(|r| Cursor {
                    timestamp: r[0].as_i64().unwrap_or_default(),
                    record_id: r[1].as_str().unwrap_or_default().to_string(),
                })
            } else {
                None
            };
            Ok(Page { items, next_cursor })
        })
    }

    fn metric_names<'a>(
        &'a self,
        q: &'a Query,
        scope: &'a Scope,
    ) -> StorageFuture<'a, Vec<String>> {
        Box::pin(async move {
            self.init().await?;
            let sql = format!(
                "SELECT DISTINCT metric_name FROM pertisk_metrics WHERE {} ORDER BY metric_name LIMIT 1000",
                where_clause(q, scope)?
            );
            Ok(self
                .sql(&sql)
                .await?
                .into_iter()
                .filter_map(|r| r.first().and_then(Value::as_str).map(str::to_string))
                .collect())
        })
    }

    fn health(&self) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            self.init().await?;
            self.sql("SELECT 1").await?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_persists() {
        let dir = std::env::temp_dir().join(format!("pertisk-meta-{}", uuid_like()));
        let path = dir.join("meta.redb");
        {
            let m = Metadata::open(&path).unwrap();
            assert!(m.insert_new("users", "admin", &1).unwrap());
            assert!(!m.insert_new("users", "admin", &2).unwrap());
            m.put("dashboards", "a", &"dashboard").unwrap();
        }
        {
            let m = Metadata::open(&path).unwrap();
            assert_eq!(m.get::<i32>("users", "admin").unwrap(), Some(1));
            assert!(m.delete("dashboards", "a").unwrap());
            assert_eq!(m.count("dashboards").unwrap(), 0);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn uuid_like() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    #[test]
    fn query_enforces_scope_and_quotes_values() {
        let q = Query {
            cluster_id: Some("other".into()),
            search: Some("x' OR '1'='1".into()),
            ..Default::default()
        };
        let scope = Scope {
            cluster_id: Some("allowed".into()),
            namespace: Some("team".into()),
        };
        let w = where_clause(&q, &scope).unwrap();
        assert!(w.contains("cluster_id = 'allowed'"));
        assert!(w.contains("namespace = 'team'"));
        assert!(w.contains("'x'' or ''1''=''1'"));
    }

    async fn mock_server(responses: Vec<(u16, &'static str)>) -> (String, Arc<AtomicU64>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicU64::new(0));
        let c = count.clone();
        tokio::spawn(async move {
            for (status, body) in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let _ = socket.read(&mut buf).await;
                c.fetch_add(1, Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (format!("http://{addr}"), count)
    }

    #[tokio::test]
    async fn retries_transient_database_failures() {
        let (url, count) = mock_server(vec![
            (503, r#"{"error":"unavailable"}"#),
            (429, r#"{"error":"slow down"}"#),
            (200, r#"{"output":[{"records":{"rows":[[1]]}}]}"#),
        ])
        .await;
        let db = Greptime::new(&url, None, Retention::default()).unwrap();
        let rows = db.sql("SELECT 1").await.unwrap();
        assert_eq!(rows, vec![vec![serde_json::json!(1)]]);
        assert_eq!(count.load(Ordering::SeqCst), 3);
        assert_eq!(db.stats.retries.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn does_not_retry_invalid_queries() {
        let (url, count) = mock_server(vec![
            (400, r#"{"error":"invalid SQL"}"#),
            (200, r#"{"output":[]}"#),
        ])
        .await;
        let db = Greptime::new(&url, None, Retention::default()).unwrap();
        assert!(db.sql("bad").await.is_err());
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
