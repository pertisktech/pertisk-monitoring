use crate::{auth, ApiError, ApiResult, App};
use axum::{
    extract::{Query as UrlQuery, State},
    http::HeaderMap,
    Json,
};
use pertisk_common::*;
use pertisk_storage::{validate_query, Page, Signal};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub fn permit(app: &App) -> ApiResult<tokio::sync::SemaphorePermit<'_>> {
    app.query_limit.try_acquire().map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many concurrent queries",
        )
    })
}

async fn run(app: &App, signal: Signal, q: &Query, user: &auth::User) -> ApiResult<Page<Value>> {
    validate_query(q).map_err(|e| ApiError::bad(&e.to_string()))?;
    let _permit = app.query_limit.try_acquire().map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many concurrent queries",
        )
    })?;
    app.storage
        .query(signal, q, &user.scope)
        .await
        .map_err(ApiError::storage)
}

pub async fn logs(
    State(app): State<App>,
    h: HeaderMap,
    Json(mut q): Json<Query>,
) -> ApiResult<Json<Page<Value>>> {
    let u = auth::current(&app, &h)?;
    q.limit = Some(q.limit.unwrap_or(100).min(1000));
    Ok(Json(run(&app, Signal::Logs, &q, &u).await?))
}

pub async fn events(
    State(app): State<App>,
    h: HeaderMap,
    UrlQuery(params): UrlQuery<std::collections::HashMap<String, String>>,
) -> ApiResult<Json<Page<Value>>> {
    let u = auth::current(&app, &h)?;
    let mut object = serde_json::Map::new();
    for (key, value) in &params {
        match key.as_str() {
            "from" | "to" | "limit" => {
                let n: i64 = value
                    .parse()
                    .map_err(|_| ApiError::bad(&format!("invalid {key}")))?;
                object.insert(key.clone(), json!(n));
            }
            "cluster_id" | "namespace" | "node" | "pod" | "severity" | "search" | "name" => {
                object.insert(key.clone(), json!(value));
            }
            _ => {}
        }
    }
    if let (Some(ts), Some(id)) = (params.get("cursor_timestamp"), params.get("cursor_id")) {
        let timestamp = ts.parse().map_err(|_| ApiError::bad("invalid cursor"))?;
        object.insert(
            "cursor".into(),
            json!(Cursor {
                timestamp,
                record_id: id.clone()
            }),
        );
    }
    let mut q: Query =
        serde_json::from_value(Value::Object(object)).map_err(|e| ApiError::bad(&e.to_string()))?;
    q.limit = Some(q.limit.unwrap_or(100).min(1000));
    Ok(Json(run(&app, Signal::Events, &q, &u).await?))
}

pub async fn names(
    State(app): State<App>,
    h: HeaderMap,
    UrlQuery(q): UrlQuery<Query>,
) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &h)?;
    validate_query(&q).map_err(|e| ApiError::bad(&e.to_string()))?;
    let _permit = app.query_limit.try_acquire().map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many concurrent queries",
        )
    })?;
    let names = app
        .storage
        .metric_names(&q, &u.scope)
        .await
        .map_err(ApiError::storage)?;
    Ok(Json(json!(names)))
}

#[derive(Deserialize)]
pub struct MetricQuery {
    #[serde(flatten)]
    query: Query,
    aggregation: Option<String>,
    #[serde(default)]
    source: pertisk_storage::analytics::MetricSource,
}

fn series_key(m: &MetricRecord) -> String {
    let r = &m.resource;
    serde_json::to_string(&(
        &r.cluster_id,
        &r.node,
        &r.namespace,
        &r.pod,
        &r.pod_uid,
        &r.container,
        &m.name,
        &m.labels,
    ))
    .unwrap_or_default()
}

/// Convert cumulative samples into per-second rates, accounting for counter resets.
fn increments(metrics: &[MetricRecord]) -> Vec<(i64, f64, f64, usize)> {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, m) in metrics.iter().enumerate() {
        groups.entry(series_key(m)).or_default().push(i);
    }
    let mut out = vec![];
    for (_, mut indices) in groups {
        indices.sort_by_key(|i| metrics[*i].timestamp);
        for pair in indices.windows(2) {
            let a = &metrics[pair[0]];
            let b = &metrics[pair[1]];
            let dt = (b.timestamp - a.timestamp) as f64 / 1000.0;
            if dt <= 0.0 {
                continue;
            }
            let delta = if b.value >= a.value {
                b.value - a.value
            } else {
                b.value
            };
            out.push((b.timestamp, delta, dt, pair[1]));
        }
    }
    out
}

async fn fetch_metrics(
    app: &App,
    q: &Query,
    u: &auth::User,
) -> ApiResult<(Vec<MetricRecord>, bool)> {
    let mut q = q.clone();
    q.limit = Some(20000);
    let page = run(app, Signal::Metrics, &q, u).await?;
    let truncated = page.next_cursor.is_some();
    let mut metrics: Vec<MetricRecord> = page
        .items
        .into_iter()
        .map(serde_json::from_value)
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| ApiError::internal(e.into()))?;
    metrics.sort_by_key(|m| m.timestamp);
    Ok((metrics, truncated))
}

pub async fn metrics(
    State(app): State<App>,
    h: HeaderMap,
    Json(input): Json<MetricQuery>,
) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &h)?;
    let q = input.query;
    let aggregation = input.aggregation.unwrap_or_else(|| "avg".into());
    if !matches!(aggregation.as_str(), "avg" | "sum" | "min" | "max" | "rate") {
        return Err(ApiError::bad("unsupported aggregation"));
    }
    let (from, to) = validate_query(&q).map_err(|e| ApiError::bad(&e.to_string()))?;
    if let Some(db) = app.storage.greptime() {
        let _permit = permit(&app)?;
        let result = db
            .aggregate_metrics(&q, &u.scope, &aggregation, input.source)
            .await
            .map_err(ApiError::storage)?;
        return Ok(Json(json!(result)));
    }
    let (data, truncated) = fetch_metrics(&app, &q, &u).await?;
    let step = ((to - from) / 120).max(1000);
    let mut buckets: BTreeMap<i64, Vec<f64>> = BTreeMap::new();

    if aggregation == "rate" {
        // Sum rates across series within each bucket by averaging each series first.
        let mut per: BTreeMap<(i64, String), Vec<f64>> = BTreeMap::new();
        for (ts, delta, dt, i) in increments(&data) {
            per.entry((ts / step * step, series_key(&data[i])))
                .or_default()
                .push(delta / dt);
        }
        let mut totals: BTreeMap<i64, f64> = BTreeMap::new();
        for ((ts, _), values) in per {
            *totals.entry(ts).or_default() += values.iter().sum::<f64>() / values.len() as f64;
        }
        for (ts, v) in totals {
            buckets.insert(ts, vec![v]);
        }
    } else if aggregation == "sum" {
        // Average repeated samples from the same series, then sum across series.
        let mut per: BTreeMap<(i64, String), Vec<f64>> = BTreeMap::new();
        for m in &data {
            per.entry((m.timestamp / step * step, series_key(m)))
                .or_default()
                .push(m.value);
        }
        let mut totals: BTreeMap<i64, f64> = BTreeMap::new();
        for ((ts, _), values) in per {
            *totals.entry(ts).or_default() += values.iter().sum::<f64>() / values.len() as f64;
        }
        for (ts, v) in totals {
            buckets.insert(ts, vec![v]);
        }
    } else {
        for m in &data {
            buckets
                .entry(m.timestamp / step * step)
                .or_default()
                .push(m.value);
        }
    }

    let points: Vec<_> = buckets
        .into_iter()
        .map(|(timestamp, values)| {
            let value = match aggregation.as_str() {
                "min" => values.iter().copied().fold(f64::INFINITY, f64::min),
                "max" => values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                _ => values.iter().sum::<f64>() / values.len() as f64,
            };
            json!({"timestamp":timestamp,"value":value})
        })
        .collect();

    // Latest sample for each series, useful for node and sensor tables.
    let mut latest: BTreeMap<String, &MetricRecord> = BTreeMap::new();
    for m in &data {
        latest.insert(series_key(m), m);
    }
    let latest: Vec<_> = latest.into_values().take(1000).collect();
    Ok(Json(json!({
        "points":points,
        "latest":latest,
        "truncated":truncated,
        "step_ms":step
    })))
}

fn histogram_quantile(buckets: &BTreeMap<String, f64>, quantile: f64) -> Option<f64> {
    let mut b: Vec<(f64, f64)> = buckets
        .iter()
        .filter_map(|(k, v)| {
            let bound = if k == "+Inf" {
                f64::INFINITY
            } else {
                k.parse().ok()?
            };
            Some((bound, *v))
        })
        .collect();
    b.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total = b.last()?.1;
    if total <= 0.0 {
        return None;
    }
    let rank = total * quantile;
    let mut lower = 0.0;
    let mut previous = 0.0;
    for (upper, count) in b {
        if count >= rank {
            if upper.is_infinite() {
                return Some(lower);
            }
            if count <= previous {
                return Some(upper);
            }
            return Some(lower + (upper - lower) * (rank - previous) / (count - previous));
        }
        lower = upper;
        previous = count;
    }
    None
}

pub async fn performance(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Query>,
) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &h)?;
    validate_query(&q).map_err(|e| ApiError::bad(&e.to_string()))?;
    if let Some(db) = app.storage.greptime() {
        let _permit = permit(&app)?;
        let mut rq = q.clone();
        rq.name = Some("http_requests_total".into());
        let mut hq = q.clone();
        hq.name = Some("http_request_duration_seconds_bucket".into());
        let (requests, t1) = db
            .counter_summary(&rq, &u.scope)
            .await
            .map_err(ApiError::storage)?;
        let (hist, t2) = db
            .counter_summary(&hq, &u.scope)
            .await
            .map_err(ApiError::storage)?;
        let mut total = 0.0;
        let mut errors = 0.0;
        let mut rate = 0.0;
        let mut endpoints: BTreeMap<String, (f64, f64)> = BTreeMap::new();
        for summary in requests {
            let m = &summary.metric;
            let delta = summary.delta;
            total += delta;
            let status = m
                .labels
                .get("status")
                .or_else(|| m.labels.get("code"))
                .map(String::as_str)
                .unwrap_or("");
            let is_error = status.starts_with('5');
            if is_error {
                errors += delta;
            }
            if summary.duration > 0.0 {
                rate += delta / summary.duration;
            }
            let endpoint = m
                .labels
                .get("path")
                .or_else(|| m.labels.get("route"))
                .cloned()
                .unwrap_or_else(|| {
                    if m.resource.pod.is_empty() {
                        "unknown".into()
                    } else {
                        m.resource.pod.clone()
                    }
                });
            let e = endpoints.entry(endpoint).or_default();
            e.0 += delta;
            if is_error {
                e.1 += delta;
            }
        }
        let mut buckets = BTreeMap::new();
        for summary in hist {
            if let Some(le) = summary.metric.labels.get("le") {
                *buckets.entry(le.clone()).or_insert(0.0) += summary.delta;
            }
        }
        let endpoints: Vec<_> = endpoints
            .into_iter()
            .map(|(name, (requests, errors))| {
                json!({"name":name,"requests":requests,"errors":errors})
            })
            .collect();
        return Ok(Json(json!({
            "requests":total,
            "errors":errors,
            "request_rate":rate,
            "error_rate":if total > 0.0 {errors / total * 100.0} else {0.0},
            "p50":histogram_quantile(&buckets, 0.50),
            "p95":histogram_quantile(&buckets, 0.95),
            "p99":histogram_quantile(&buckets, 0.99),
            "endpoints":endpoints,
            "truncated":t1 || t2
        })));
    }
    let mut rq = q.clone();
    rq.name = Some("http_requests_total".into());
    let (requests, t1) = fetch_metrics(&app, &rq, &u).await?;
    let mut hq = q.clone();
    hq.name = Some("http_request_duration_seconds_bucket".into());
    let (hist, t2) = fetch_metrics(&app, &hq, &u).await?;

    let mut total = 0.0;
    let mut errors = 0.0;
    let mut rate = 0.0;
    let mut per_series: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    let mut endpoints: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for (_, delta, dt, i) in increments(&requests) {
        let m = &requests[i];
        total += delta;
        let status = m
            .labels
            .get("status")
            .or_else(|| m.labels.get("code"))
            .map(String::as_str)
            .unwrap_or("");
        let is_error = status.starts_with('5');
        if is_error {
            errors += delta;
        }
        let entry = per_series.entry(series_key(m)).or_default();
        entry.0 += delta;
        entry.1 += dt;
        let endpoint = m
            .labels
            .get("path")
            .or_else(|| m.labels.get("route"))
            .cloned()
            .unwrap_or_else(|| {
                if m.resource.pod.is_empty() {
                    "unknown".into()
                } else {
                    m.resource.pod.clone()
                }
            });
        let e = endpoints.entry(endpoint).or_default();
        e.0 += delta;
        if is_error {
            e.1 += delta;
        }
    }
    for (_, (delta, dt)) in per_series {
        if dt > 0.0 {
            rate += delta / dt;
        }
    }
    let mut buckets = BTreeMap::new();
    for (_, delta, _, i) in increments(&hist) {
        if let Some(le) = hist[i].labels.get("le") {
            *buckets.entry(le.clone()).or_insert(0.0) += delta;
        }
    }
    let endpoints: Vec<_> = endpoints
        .into_iter()
        .map(|(name, (requests, errors))| json!({"name":name,"requests":requests,"errors":errors}))
        .collect();
    Ok(Json(json!({
        "requests":total,
        "errors":errors,
        "request_rate":rate,
        "error_rate":if total > 0.0 {errors / total * 100.0} else {0.0},
        "p50":histogram_quantile(&buckets, 0.50),
        "p95":histogram_quantile(&buckets, 0.95),
        "p99":histogram_quantile(&buckets, 0.99),
        "endpoints":endpoints,
        "truncated":t1 || t2
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculates_rates_with_resets() {
        let data: Vec<_> = [(1000, 10.0), (2000, 15.0), (3000, 2.0)]
            .into_iter()
            .map(|(timestamp, value)| MetricRecord {
                timestamp,
                value,
                ..Default::default()
            })
            .collect();
        let d: Vec<_> = increments(&data).iter().map(|x| x.1).collect();
        assert_eq!(d, vec![5.0, 2.0]);
    }

    #[test]
    fn calculates_histogram_percentiles() {
        let b = BTreeMap::from([
            ("1".into(), 50.0),
            ("2".into(), 100.0),
            ("+Inf".into(), 100.0),
        ]);
        assert_eq!(histogram_quantile(&b, 0.5), Some(1.0));
        assert!((histogram_quantile(&b, 0.95).unwrap() - 1.9).abs() < 1e-9);
    }
}
