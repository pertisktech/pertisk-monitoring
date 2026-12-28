use crate::*;
use serde_json::json;
use std::collections::BTreeSet;

pub const MINUTE: i64 = 60_000;
pub const PROM_COLUMNS: &str =
    "ts, cluster_id, namespace, node, pod, pod_uid, container, metric_name, labels, metric_type, le, metric_value";

fn json_text(path: &str) -> String {
    format!("COALESCE(json_get_string(parse_json(payload), '$.{path}'), '')")
}

fn labels_expr() -> &'static str {
    r#"COALESCE((regexp_match(payload, ',"metric_type":"[^"]*","value":[^,]*,"labels":(.*)}$'))[1], '{}')"#
}

fn series_expr() -> String {
    let parts = [
        "COALESCE(cluster_id, '')".to_string(),
        "COALESCE(node, '')".to_string(),
        "COALESCE(namespace, '')".to_string(),
        "COALESCE(pod, '')".to_string(),
        json_text("resource.pod_uid"),
        json_text("resource.container"),
        "COALESCE(metric_name, '')".to_string(),
        labels_expr().to_string(),
    ];
    let encoded: Vec<String> = parts
        .iter()
        .map(|p| format!("CAST(length({p}) AS STRING), ':', {p}"))
        .collect();
    format!("md5(concat({}))", encoded.join(", "))
}

/// Compute the same series identifier used by existing metric rollups.
pub(crate) fn metric_series(m: &MetricRecord) -> Result<String> {
    use md5::{Digest, Md5};
    use std::fmt::Write;
    let r = &m.resource;
    let labels = serde_json::to_string(&m.labels)?;
    let mut hash = Md5::new();
    for part in [
        &r.cluster_id,
        &r.node,
        &r.namespace,
        &r.pod,
        &r.pod_uid,
        &r.container,
        &m.name,
        &labels,
    ] {
        hash.update(part.chars().count().to_string().as_bytes());
        hash.update(b":");
        hash.update(part.as_bytes());
    }
    let mut out = String::with_capacity(32);
    for byte in hash.finalize() {
        write!(out, "{byte:02x}").expect("writing to a string cannot fail");
    }
    Ok(out)
}

fn raw_base(condition: &str) -> String {
    format!(
        "SELECT CAST(ts AS BIGINT) AS t, record_id AS rid, cluster_id, namespace, node, pod,
         metric_name, severity, body, metric_value AS v, payload, COALESCE(series, {}) AS series
         FROM pertisk_metrics WHERE {condition}",
        series_expr()
    )
}

fn and(a: String, b: &str) -> String {
    if b.is_empty() {
        a
    } else {
        format!("{a} AND {b}")
    }
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn int(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_f64().map(|f| f as i64))
        .unwrap_or(0)
}

fn decode(v: &Value) -> Result<Value> {
    let s = v.as_str().context("invalid stored record")?;
    Ok(serde_json::from_str(s)?)
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum MetricSource {
    #[default]
    Auto,
    Raw,
    Rollup,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricPoint {
    pub timestamp: i64,
    pub value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricResult {
    pub points: Vec<MetricPoint>,
    pub latest: Vec<MetricRecord>,
    pub truncated: bool,
    pub step_ms: i64,
    pub source: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct RollupState {
    /// Inclusive start of the rolled-up range.
    pub start: i64,
    /// Exclusive end of the rolled-up range.
    pub end: i64,
    pub updated: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromQuery {
    pub query: String,
    #[serde(default)]
    pub time: Option<i64>,
    #[serde(default)]
    pub from: Option<i64>,
    #[serde(default)]
    pub to: Option<i64>,
    #[serde(default)]
    pub step_seconds: Option<u64>,
}

fn raw_units(condition: &str) -> String {
    format!(
        "SELECT series, t AS bucket_time, t AS first_ts, t AS last_ts,
         rid AS first_id, rid AS last_id, v AS first_metric, v AS last_metric,
         CAST(1 AS BIGINT) AS sample_count, v AS sum_value, v AS min_metric, v AS max_metric,
         CAST(0 AS DOUBLE) AS delta_sum, CAST(0 AS DOUBLE) AS duration_sum,
         CAST(0 AS DOUBLE) AS rate_sum, CAST(0 AS BIGINT) AS rate_count, payload
         FROM ({}) raw_data",
        raw_base(condition)
    )
}

fn increments_cte(units: &str) -> String {
    format!(
        "WITH units AS ({units}),
        w AS (
          SELECT *,
            LAG(last_metric) OVER (PARTITION BY series ORDER BY first_ts, first_id) AS pv,
            LAG(last_ts) OVER (PARTITION BY series ORDER BY first_ts, first_id) AS pt
          FROM units
        ),
        d AS (
          SELECT *,
            delta_sum + CASE WHEN pt IS NOT NULL AND first_ts > pt
              THEN CASE WHEN first_metric >= pv THEN first_metric - pv ELSE first_metric END
              ELSE 0.0 END AS total_delta,
            duration_sum + CASE WHEN pt IS NOT NULL AND first_ts > pt
              THEN CAST(first_ts - pt AS DOUBLE) / 1000.0 ELSE 0.0 END AS total_duration,
            rate_sum + CASE WHEN pt IS NOT NULL AND first_ts > pt
              THEN (CASE WHEN first_metric >= pv THEN first_metric - pv ELSE first_metric END)
                   / (CAST(first_ts - pt AS DOUBLE) / 1000.0) ELSE 0.0 END AS total_rates,
            rate_count + CASE WHEN pt IS NOT NULL AND first_ts > pt THEN 1 ELSE 0 END AS total_rate_count
          FROM w
        )"
    )
}

impl Greptime {
    pub(crate) async fn backfill_metric_series(&self) -> Result<()> {
        let mut previous = None;
        loop {
            let bounds = self
                .sql(
                    "SELECT MIN(t), MAX(t) FROM (
                       SELECT CAST(ts AS BIGINT) AS t FROM pertisk_metrics
                       WHERE series IS NULL ORDER BY ts LIMIT 20000
                     ) pending",
                )
                .await?;
            let Some(bound) = bounds.first() else {
                break;
            };
            let (Some(start), Some(end)) = (
                bound.first().and_then(Value::as_i64),
                bound.get(1).and_then(Value::as_i64),
            ) else {
                break;
            };
            ensure!(
                previous != Some((start, end)),
                "metric series backfill made no progress"
            );
            previous = Some((start, end));
            self.sql(&format!(
                "INSERT INTO pertisk_metrics
                 (ts, cluster_id, namespace, node, pod, record_id, metric_name, severity, body, metric_value, payload, series)
                 SELECT ts, cluster_id, namespace, node, pod, record_id, metric_name, severity, body, metric_value, payload, {}
                 FROM pertisk_metrics
                 WHERE series IS NULL AND ts >= {start} AND ts <= {end}",
                series_expr()
            ))
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn state_get(&self, key: &str) -> Result<Option<String>> {
        let rows = self
            .sql(&format!(
                "SELECT state_value FROM pertisk_storage_state WHERE state_key = {}",
                lit(key)
            ))
            .await?;
        Ok(rows
            .first()
            .and_then(|r| r.first())
            .and_then(Value::as_str)
            .map(str::to_string))
    }

    pub(crate) async fn state_put(&self, key: &str, value: &str) -> Result<()> {
        self.sql(&format!(
            "INSERT INTO pertisk_storage_state (ts, state_key, state_value) VALUES (1, {}, {})",
            lit(key),
            lit(value)
        ))
        .await?;
        Ok(())
    }

    pub async fn rollup_state(&self) -> Result<RollupState> {
        self.init().await?;
        match self.state_get("rollups").await? {
            Some(s) => Ok(serde_json::from_str(&s)?),
            None => Ok(RollupState::default()),
        }
    }

    /// Decide which complete minutes can be read from rollups.
    async fn source_units(
        &self,
        q: &Query,
        scope: &Scope,
        source: MetricSource,
    ) -> Result<(String, bool)> {
        self.init().await?;
        let (from, to) = validate_query(q)?;
        let use_rollups = match source {
            MetricSource::Raw => false,
            MetricSource::Rollup => true,
            MetricSource::Auto => {
                if to - from > 6 * 3600 * 1000
                    || from < now_ms() - self.retention.metrics_days as i64 * 86_400_000
                {
                    true
                } else if to - from >= 15 * MINUTE {
                    // Raw queries scan the whole time range, even when few samples match the filters.
                    let rows = self
                        .sql(&format!(
                            "SELECT SUM(sample_count) FROM pertisk_metrics_1m WHERE ts >= {from} AND ts <= {to}"
                        ))
                        .await?;
                    rows.first()
                        .and_then(|r| r.first())
                        .and_then(Value::as_f64)
                        .is_some_and(|count| count > 100_000.0)
                } else {
                    false
                }
            }
        };
        if !use_rollups {
            return Ok((raw_units(&where_clause(q, scope)?), false));
        }

        // Bring late data up to date before reading rollups.
        let dirty = self.dirty_minutes().await?;
        if !dirty.is_empty() {
            self.refresh_dirty_rollups().await?;
        }
        let state = self.rollup_state().await?;
        if state.end <= state.start {
            return Ok((raw_units(&where_clause(q, scope)?), false));
        }
        let start = ceil_minute(from.max(state.start));
        let end = (to.saturating_add(1)).div_euclid(MINUTE) * MINUTE;
        let end = end.min(state.end);
        if start >= end {
            return Ok((raw_units(&where_clause(q, scope)?), false));
        }
        let filters = filter_clause(q, scope);
        let mut parts = Vec::new();
        if from < start {
            parts.push(raw_units(&and(
                format!("ts >= {from} AND ts < {start}"),
                &filters,
            )));
        }
        parts.push(format!(
            "SELECT series, CAST(ts AS BIGINT) AS bucket_time, first_ts, last_ts, first_id, last_id,
             first_metric, last_metric, sample_count, sum_value, min_metric, max_metric,
             delta_sum, duration_sum, rate_sum, rate_count, payload
             FROM pertisk_metrics_1m WHERE {}",
            and(format!("ts >= {start} AND ts < {end}"), &filters)
        ));
        if end <= to {
            parts.push(raw_units(&and(
                format!("ts >= {end} AND ts <= {to}"),
                &filters,
            )));
        }
        Ok((parts.join(" UNION ALL "), true))
    }

    pub async fn aggregate_metrics(
        &self,
        q: &Query,
        scope: &Scope,
        aggregation: &str,
        source: MetricSource,
    ) -> Result<MetricResult> {
        ensure!(
            matches!(aggregation, "avg" | "sum" | "min" | "max" | "rate"),
            "unsupported aggregation"
        );
        let (from, to) = validate_query(q)?;
        let (units, rolled) = self.source_units(q, scope, source).await?;
        let mut step = ((to - from) / 120).max(1000);
        if rolled {
            step = ceil_minute(step).max(MINUTE);
        }
        let bucket = format!("(bucket_time / {step}) * {step}");
        let sql = match aggregation {
            "sum" => format!(
                "WITH units AS ({units}),
                 p AS (SELECT {bucket} AS bucket, series, SUM(sum_value) / SUM(sample_count) AS v
                       FROM units GROUP BY {bucket}, series)
                 SELECT bucket, SUM(v) FROM p GROUP BY bucket ORDER BY bucket"
            ),
            "rate" => format!(
                "{}, p AS (
                   SELECT {bucket} AS bucket, series,
                          SUM(total_rates) / NULLIF(SUM(total_rate_count), 0) AS v
                   FROM d GROUP BY {bucket}, series)
                 SELECT bucket, SUM(v) FROM p WHERE v IS NOT NULL GROUP BY bucket ORDER BY bucket",
                increments_cte(&units)
            ),
            "min" => format!(
                "WITH units AS ({units}) SELECT {bucket} AS bucket, MIN(min_metric)
                 FROM units GROUP BY {bucket} ORDER BY bucket"
            ),
            "max" => format!(
                "WITH units AS ({units}) SELECT {bucket} AS bucket, MAX(max_metric)
                 FROM units GROUP BY {bucket} ORDER BY bucket"
            ),
            _ => format!(
                "WITH units AS ({units}) SELECT {bucket} AS bucket, SUM(sum_value) / SUM(sample_count)
                 FROM units GROUP BY {bucket} ORDER BY bucket"
            ),
        };
        let latest_sql = format!(
            "WITH units AS ({units})
             SELECT last_value(payload ORDER BY last_ts ASC, last_id ASC)
             FROM units GROUP BY series ORDER BY series LIMIT 1001"
        );
        let (rows, latest_rows) = tokio::try_join!(self.sql(&sql), self.sql(&latest_sql))?;
        let mut points = Vec::new();
        for r in rows {
            if let (Some(t), Some(v)) = (r.first(), r.get(1).and_then(Value::as_f64)) {
                if v.is_finite() {
                    points.push(MetricPoint {
                        timestamp: int(t),
                        value: v,
                    });
                }
            }
        }
        let truncated = latest_rows.len() > 1000;
        let mut latest = Vec::new();
        for r in latest_rows.iter().take(1000) {
            latest.push(serde_json::from_value(decode(&r[0])?)?);
        }
        Ok(MetricResult {
            points,
            latest,
            truncated,
            step_ms: step,
            source: if rolled { "rollup" } else { "raw" }.into(),
        })
    }

    /// Return per-series counter increments, aggregated in the database.
    pub async fn counter_summary(
        &self,
        q: &Query,
        scope: &Scope,
    ) -> Result<(Vec<CounterSummary>, bool)> {
        let (units, _) = self.source_units(q, scope, MetricSource::Auto).await?;
        let sql = format!(
            "{} SELECT series, SUM(total_delta), SUM(total_duration),
                      last_value(payload ORDER BY last_ts ASC, last_id ASC)
               FROM d GROUP BY series
               HAVING SUM(total_rate_count) > 0
               ORDER BY series LIMIT 20001",
            increments_cte(&units)
        );
        let mut rows = self.sql(&sql).await?;
        let truncated = rows.len() > 20000;
        rows.truncate(20000);
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(CounterSummary {
                delta: num(&r[1]),
                duration: num(&r[2]),
                metric: serde_json::from_value(decode(&r[3])?)?,
            });
        }
        Ok((out, truncated))
    }

    pub async fn scalar(&self, signal: Signal, q: &Query, scope: &Scope) -> Result<Option<f64>> {
        self.init().await?;
        let expr = if signal == Signal::Metrics {
            "AVG(metric_value)"
        } else {
            "COUNT(*)"
        };
        let rows = self
            .sql(&format!(
                "SELECT {expr} FROM {} WHERE {}",
                signal.table(),
                where_clause(q, scope)?
            ))
            .await?;
        Ok(rows.first().and_then(|r| r.first()).and_then(Value::as_f64))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn log_context(
        &self,
        timestamp: i64,
        record_id: &str,
        cluster_id: Option<&str>,
        before: usize,
        after: usize,
        pod_scope: bool,
        scope: &Scope,
    ) -> Result<Option<LogContext>> {
        self.init().await?;
        let mut conditions = vec![
            format!("ts = {timestamp}"),
            format!("record_id = {}", lit(record_id)),
        ];
        add_scope(&mut conditions, scope);
        if let Some(c) = cluster_id {
            conditions.push(format!("cluster_id = {}", lit(c)));
        }
        let rows = self
            .sql(&format!(
                "SELECT payload FROM pertisk_logs WHERE {} LIMIT 2",
                conditions.join(" AND ")
            ))
            .await?;
        if rows.is_empty() {
            return Ok(None);
        }
        ensure!(
            rows.len() == 1,
            "multiple logs match; specify cluster_id to select one"
        );
        let selected: LogRecord = serde_json::from_value(decode(&rows[0][0])?)?;
        let r = &selected.resource;
        let mut c = vec![
            format!("cluster_id = {}", lit(&r.cluster_id)),
            format!("namespace = {}", lit(&r.namespace)),
        ];
        add_scope(&mut c, scope);
        if !r.pod_uid.is_empty() {
            c.push(format!(
                "{} = {}",
                json_text("resource.pod_uid"),
                lit(&r.pod_uid)
            ));
        } else {
            c.push(format!("pod = {}", lit(&r.pod)));
            c.push(format!("node = {}", lit(&r.node)));
            c.push(format!("{} = ''", json_text("resource.pod_uid")));
        }
        if !pod_scope {
            c.push(format!(
                "{} = {}",
                json_text("resource.container"),
                lit(&r.container)
            ));
        }
        let condition = c.join(" AND ");
        let id = lit(record_id);
        let before_sql = format!(
            "SELECT payload FROM pertisk_logs WHERE {condition}
             AND (ts < {timestamp} OR (ts = {timestamp} AND record_id < {id}))
             ORDER BY ts DESC, record_id DESC LIMIT {}",
            before + 1
        );
        let after_sql = format!(
            "SELECT payload FROM pertisk_logs WHERE {condition}
             AND (ts > {timestamp} OR (ts = {timestamp} AND record_id > {id}))
             ORDER BY ts ASC, record_id ASC LIMIT {}",
            after + 1
        );
        let (mut b, mut a) = tokio::try_join!(self.sql(&before_sql), self.sql(&after_sql))?;
        let has_before = b.len() > before;
        let has_after = a.len() > after;
        b.truncate(before);
        a.truncate(after);
        b.reverse();
        let parse = |rows: Vec<Vec<Value>>| -> Result<Vec<LogRecord>> {
            rows.iter()
                .map(|r| Ok(serde_json::from_value(decode(&r[0])?)?))
                .collect()
        };
        Ok(Some(LogContext {
            selected,
            before: parse(b)?,
            after: parse(a)?,
            has_before,
            has_after,
        }))
    }

    pub async fn ensure_prom(&self) -> Result<()> {
        self.init().await?;
        if self.prom_backfilled.load(Ordering::Acquire) {
            return Ok(());
        }
        let _lock = self.prom_lock.lock().await;
        if self.prom_backfilled.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.state_get("prom_backfill").await?.as_deref() != Some("1") {
            let bounds = self
                .sql("SELECT MIN(CAST(ts AS BIGINT)), MAX(CAST(ts AS BIGINT)) FROM pertisk_metrics")
                .await?;
            if let Some(row) = bounds.first() {
                if !row[0].is_null() && !row[1].is_null() {
                    let mut start = int(&row[0]);
                    let end = int(&row[1]);
                    while start <= end {
                        let next = start.saturating_add(6 * 3600 * 1000);
                        // Serialize each backfill chunk with backups.
                        let _guard = self.gate().enter().await;
                        self.sql(&format!(
                            "INSERT INTO pertisk_prom_metrics ({PROM_COLUMNS})
                             SELECT ts, cluster_id, namespace, node, pod, {}, {}, metric_name,
                                    {}, {}, {}, metric_value
                             FROM pertisk_metrics WHERE ts >= {start} AND ts < {next}",
                            json_text("resource.pod_uid"),
                            json_text("resource.container"),
                            labels_expr(),
                            json_text("metric_type"),
                            json_text("labels.le"),
                        ))
                        .await?;
                        start = next;
                    }
                }
            }
            let _guard = self.gate().enter().await;
            self.state_put("prom_backfill", "1").await?;
        }
        self.prom_backfilled.store(true, Ordering::Release);
        Ok(())
    }

    pub async fn promql(&self, q: &PromQuery) -> Result<Value> {
        self.ensure_prom().await?;
        let mut form = vec![("query", q.query.clone())];
        let endpoint = if let (Some(from), Some(to)) = (q.from, q.to) {
            form.push(("start", format!("{:.3}", from as f64 / 1000.0)));
            form.push(("end", format!("{:.3}", to as f64 / 1000.0)));
            form.push(("step", format!("{}s", q.step_seconds.unwrap_or(60))));
            "query_range"
        } else {
            let time = q.time.unwrap_or_else(now_ms);
            form.push(("time", format!("{:.3}", time as f64 / 1000.0)));
            "query"
        };
        let url = format!("{}/v1/prometheus/api/v1/{endpoint}", self.base_url);
        self.send_retry(&url, &form, false).await
    }

    async fn load_rollup_intent(&self) -> Result<i64> {
        let cached = self.rollup_intent.load(Ordering::SeqCst);
        if cached != 0 {
            return Ok(cached);
        }
        let stored = match self.state_get("rollup_intent").await? {
            Some(v) => v.parse::<i64>().context("invalid rollup state")?,
            None => 0,
        };
        self.rollup_intent.fetch_max(stored, Ordering::SeqCst);
        Ok(self.rollup_intent.load(Ordering::SeqCst))
    }

    pub(crate) async fn mark_late_rollups(&self, minutes: &BTreeSet<i64>) -> Result<()> {
        if minutes.is_empty() {
            return Ok(());
        }
        let intent = self.load_rollup_intent().await?;
        let rows: Vec<String> = minutes
            .iter()
            .filter(|m| **m < intent)
            .map(|m| {
                format!(
                    "(1, {}, {})",
                    lit(&format!("dirty/{m}/{}", uuid::Uuid::new_v4())),
                    lit(&m.to_string())
                )
            })
            .collect();
        self.insert_rows("pertisk_storage_state", "ts, state_key, state_value", rows)
            .await
    }

    async fn dirty_minutes(&self) -> Result<Vec<(String, i64)>> {
        let rows = self
            .sql(
                "SELECT state_key, state_value FROM pertisk_storage_state
                 WHERE strpos(state_key, 'dirty/') = 1 LIMIT 1000",
            )
            .await?;
        rows.into_iter()
            .map(|r| {
                let key = r[0]
                    .as_str()
                    .context("invalid dirty rollup key")?
                    .to_string();
                let minute = r[1]
                    .as_str()
                    .context("invalid dirty rollup value")?
                    .parse::<i64>()?;
                Ok((key, minute))
            })
            .collect()
    }

    async fn compute_rollups(&self, start: i64, end: i64) -> Result<()> {
        if start >= end {
            return Ok(());
        }
        let base = raw_base(&format!("ts >= {start} AND ts < {end}"));
        let sql = format!(
            "INSERT INTO pertisk_metrics_1m
             (ts, series, cluster_id, namespace, node, pod, metric_name, severity, body,
              sample_count, sum_value, min_metric, max_metric, first_metric, last_metric,
              first_ts, last_ts, first_id, last_id, delta_sum, duration_sum, rate_sum, rate_count, payload)
             WITH b AS (
               SELECT *, (t / 60000) * 60000 AS minute FROM ({base}) raw_data
             ),
             w AS (
               SELECT *,
                 LAG(v) OVER (PARTITION BY series, minute ORDER BY t, rid) AS pv,
                 LAG(t) OVER (PARTITION BY series, minute ORDER BY t, rid) AS pt
               FROM b
             )
             SELECT CAST(minute AS TIMESTAMP(3)), series, cluster_id, namespace,
               last_value(node ORDER BY t ASC, rid ASC),
               last_value(pod ORDER BY t ASC, rid ASC),
               last_value(metric_name ORDER BY t ASC, rid ASC),
               '',
               last_value(body ORDER BY t ASC, rid ASC),
               COUNT(*), SUM(v), MIN(v), MAX(v),
               first_value(v ORDER BY t ASC, rid ASC),
               last_value(v ORDER BY t ASC, rid ASC),
               MIN(t), MAX(t),
               first_value(rid ORDER BY t ASC, rid ASC),
               last_value(rid ORDER BY t ASC, rid ASC),
               SUM(CASE WHEN pt IS NOT NULL AND t > pt
                    THEN CASE WHEN v >= pv THEN v - pv ELSE v END ELSE 0.0 END),
               SUM(CASE WHEN pt IS NOT NULL AND t > pt
                    THEN CAST(t - pt AS DOUBLE) / 1000.0 ELSE 0.0 END),
               SUM(CASE WHEN pt IS NOT NULL AND t > pt
                    THEN (CASE WHEN v >= pv THEN v - pv ELSE v END)
                         / (CAST(t - pt AS DOUBLE) / 1000.0) ELSE 0.0 END),
               SUM(CASE WHEN pt IS NOT NULL AND t > pt THEN 1 ELSE 0 END),
               last_value(payload ORDER BY t ASC, rid ASC)
             FROM w GROUP BY minute, series, cluster_id, namespace"
        );
        self.sql(&sql).await?;
        Ok(())
    }

    async fn refresh_dirty_rollups(&self) -> Result<()> {
        let _guard = self.gate().enter().await;
        let _lock = self.rollup_lock.lock().await;
        self.refresh_dirty_locked().await
    }

    async fn refresh_dirty_locked(&self) -> Result<()> {
        let dirty = self.dirty_minutes().await?;
        if dirty.is_empty() {
            return Ok(());
        }
        let state = self.rollup_state().await?;
        let cutoff = now_ms() - self.retention.metrics_days as i64 * 86_400_000;
        let minutes: BTreeSet<i64> = dirty.iter().map(|(_, m)| *m).collect();
        for m in minutes {
            if m >= state.start && m < state.end && m >= cutoff {
                self.compute_rollups(m, m + MINUTE).await?;
            }
        }
        let keys: Vec<String> = dirty.iter().map(|(k, _)| lit(k)).collect();
        for chunk in keys.chunks(200) {
            self.sql(&format!(
                "DELETE FROM pertisk_storage_state WHERE state_key IN ({})",
                chunk.join(",")
            ))
            .await?;
        }
        Ok(())
    }

    /// Compute one-minute rollups for all completed minutes.
    pub async fn run_rollups(&self) -> Result<RollupState> {
        self.init().await?;
        let end = now_ms().div_euclid(MINUTE) * MINUTE;
        loop {
            let _guard = self.gate().enter().await;
            let _lock = self.rollup_lock.lock().await;
            let mut state = self.rollup_state().await?;
            if state.end == 0 {
                let rows = self
                    .sql("SELECT MIN(CAST(ts AS BIGINT)) FROM pertisk_metrics")
                    .await?;
                let min = rows
                    .first()
                    .and_then(|r| r.first())
                    .filter(|v| !v.is_null())
                    .map(int);
                let start = min
                    .map(|m| m.div_euclid(MINUTE) * MINUTE)
                    .unwrap_or(end)
                    .min(end);
                state = RollupState {
                    start,
                    end: start,
                    updated: now_ms(),
                };
            }
            if state.end < end {
                let chunk_end = (state.end + 60 * MINUTE).min(end);
                self.state_put("rollup_intent", &chunk_end.to_string())
                    .await?;
                self.rollup_intent.fetch_max(chunk_end, Ordering::SeqCst);
                self.compute_rollups(state.end, chunk_end).await?;
                state.end = chunk_end;
                state.updated = now_ms();
                self.state_put("rollups", &serde_json::to_string(&state)?)
                    .await?;
                continue;
            }
            self.refresh_dirty_locked().await?;
            return Ok(state);
        }
    }

    pub async fn usage(&self) -> Result<Value> {
        self.init().await?;
        let rows = self
            .sql(
                "SELECT t.table_name, t.table_rows, t.data_length, t.index_length,
                        r.disk_size, r.memtable_size, r.region_rows
                 FROM information_schema.tables t
                 LEFT JOIN (
                   SELECT table_id, SUM(disk_size) AS disk_size,
                          SUM(memtable_size) AS memtable_size,
                          SUM(region_rows) AS region_rows
                   FROM information_schema.region_statistics GROUP BY table_id
                 ) r ON t.table_id = r.table_id
                 WHERE t.table_schema = 'public' AND t.table_name IN
                   ('pertisk_logs','pertisk_metrics','pertisk_events','pertisk_prom_metrics','pertisk_metrics_1m')
                 ORDER BY t.table_name",
            )
            .await?;
        let mut tables = Vec::new();
        let mut total_disk = 0;
        let mut total_memory = 0;
        for r in rows {
            let disk = int(&r[4]);
            let memory = int(&r[5]);
            total_disk += disk;
            total_memory += memory;
            tables.push(json!({
                "name": r[0],
                "rows": if r[6].is_null() { int(&r[1]) } else { int(&r[6]) },
                "data_bytes": int(&r[2]),
                "index_bytes": int(&r[3]),
                "disk_bytes": disk,
                "memory_bytes": memory,
            }));
        }
        Ok(json!({
            "tables": tables,
            "disk_bytes": total_disk,
            "memory_bytes": total_memory,
        }))
    }
}

fn ceil_minute(t: i64) -> i64 {
    let rem = t.rem_euclid(MINUTE);
    if rem == 0 {
        t
    } else {
        t + MINUTE - rem
    }
}

fn add_scope(c: &mut Vec<String>, scope: &Scope) {
    if let Some(v) = &scope.cluster_id {
        c.push(format!("cluster_id = {}", lit(v)));
    }
    if let Some(v) = &scope.namespace {
        c.push(format!("namespace = {}", lit(v)));
    }
}

#[derive(Debug, Clone)]
pub struct CounterSummary {
    pub delta: f64,
    pub duration: f64,
    pub metric: MetricRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogContext {
    pub selected: LogRecord,
    pub before: Vec<LogRecord>,
    pub after: Vec<LogRecord>,
    pub has_before: bool,
    pub has_after: bool,
}
