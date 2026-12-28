#[cfg(test)]
mod api_tests;
mod auth;
mod dashboards;
mod disk_monitor;
mod openapi;
mod operations;
mod queries;

use anyhow::{ensure, Context, Result};
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{header, HeaderMap, Method, StatusCode, Uri},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{delete, get, post, put},
    Json, Router,
};
use bytes::Bytes;
use pertisk_alerts::{AlertRule, AlertState, Heartbeat};
use pertisk_common::*;
use pertisk_storage::{Greptime, Metadata, Retention, TelemetryStore};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    convert::Infallible,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{broadcast, Mutex, Semaphore};
use tower::ServiceExt;

#[derive(Clone)]
pub struct App {
    pub metadata: Arc<Metadata>,
    pub storage: Arc<dyn TelemetryStore>,
    pub cluster: String,
    pub ingest_token: Option<String>,
    pub data_dir: PathBuf,
    pub secure_cookies: bool,
    pub setup_token: Arc<Mutex<Option<String>>>,
    pub auth_lock: Arc<Mutex<()>>,
    pub login_attempts: Arc<Mutex<Vec<i64>>>,
    pub dummy_password: String,
    pub live: broadcast::Sender<LogRecord>,
    pub ingest_limit: Arc<Semaphore>,
    pub query_limit: Arc<Semaphore>,
    pub ingested: Arc<AtomicU64>,
    pub retention: Retention,
    pub web_dir: PathBuf,
    pub alt_svc: Option<String>,
    pub ext: Arc<operations::Extensions>,
    pub content_lock: Arc<Mutex<()>>,
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

pub type ApiResult<T> = std::result::Result<T, ApiError>;

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: &str) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "authentication required",
        )
    }
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "permission denied")
    }
    pub fn bad(message: &str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "resource not found")
    }
    pub fn internal(e: anyhow::Error) -> Self {
        tracing::error!("{e:#}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "internal server error",
        )
    }
    pub fn storage(e: anyhow::Error) -> Self {
        tracing::warn!("Storage request failed: {e:#}");
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
            "telemetry storage is unavailable or the query failed",
        )
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        Self::internal(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut r = (
            self.status,
            Json(json!({"code":self.code,"message":self.message})),
        )
            .into_response();
        if matches!(
            self.status,
            StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS
        ) {
            r.headers_mut()
                .insert(header::RETRY_AFTER, "5".parse().unwrap());
        }
        r
    }
}

async fn common_middleware(State(app): State<App>, req: Request, next: Next) -> Response {
    let id = uuid::Uuid::new_v4().to_string();
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let agent_path = path == "/api/v1/ingest" || path == "/api/v1/agents/heartbeat";
    let mut response = None;

    if path.starts_with("/api/")
        && !agent_path
        && !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS)
    {
        let csrf = req
            .headers()
            .get("x-pertisk-csrf")
            .and_then(|v| v.to_str().ok())
            == Some("1");
        let origin_ok = match req.headers().get(header::ORIGIN) {
            None => true,
            Some(origin) => {
                // HTTP/2 and HTTP/3 carry the host in the :authority pseudo-header.
                let authority = req.uri().authority().map(|a| a.as_str());
                let host = match req.headers().get(header::HOST) {
                    Some(value) => value
                        .to_str()
                        .ok()
                        .filter(|host| authority.is_none_or(|a| a.eq_ignore_ascii_case(host))),
                    None => authority,
                };
                match (origin.to_str().ok().and_then(|o| o.split_once("://")), host) {
                    (Some((_, origin_host)), Some(host)) => {
                        !host.is_empty() && origin_host.eq_ignore_ascii_case(host)
                    }
                    _ => false,
                }
            }
        };
        if !csrf || !origin_ok {
            response = Some(
                ApiError::new(StatusCode::FORBIDDEN, "csrf", "request verification failed")
                    .into_response(),
            );
        }
    }

    let started = std::time::Instant::now();
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "other".into());
    let read_only_post = matches!(
        path.as_str(),
        "/api/v1/metrics/query"
            | "/api/v1/metrics/promql"
            | "/api/v1/performance"
            | "/api/v1/logs/search"
            | "/api/v1/logs/context"
    );
    let mutating = path.starts_with("/api/")
        && !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS)
        && !read_only_post
        && !(path == "/api/v1/backups" && method == Method::POST);

    let mut response = match response {
        Some(r) => r,
        None if mutating => match app.metadata.gate.try_enter_now() {
            Ok(_guard) => {
                let gate = app.metadata.gate.clone();
                gate.within(next.run(req)).await
            }
            Err(_) => {
                if path == "/api/v1/ingest" {
                    app.ext.rejected_batches.fetch_add(1, Ordering::Relaxed);
                }
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "backup_in_progress",
                    "writes are temporarily paused for a backup",
                )
                .into_response()
            }
        },
        None => next.run(req).await,
    };
    app.ext
        .stats
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(&route, response.status().as_u16(), started.elapsed());

    if path.starts_with("/api/") && response.status().is_client_error()
        || response.status().is_server_error()
    {
        let status = response.status();
        let headers = response.headers().clone();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, MAX_BODY)
            .await
            .unwrap_or_default();
        let mut value: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            json!({
                "code": status.canonical_reason().unwrap_or("error"),
                "message": String::from_utf8_lossy(&bytes)
            })
        });
        if !value.is_object() {
            value = json!({"code":"error","message":value.to_string()});
        }
        value["request_id"] = json!(id);
        response = (parts.status, Json(value)).into_response();
        if let Some(retry) = headers.get(header::RETRY_AFTER) {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, retry.clone());
        }
    }

    let h = response.headers_mut();
    h.insert("x-request-id", id.parse().unwrap());
    h.insert("x-content-type-options", "nosniff".parse().unwrap());
    h.insert("x-frame-options", "DENY".parse().unwrap());
    h.insert("referrer-policy", "same-origin".parse().unwrap());
    if let Some(alt) = &app.alt_svc {
        h.insert("alt-svc", alt.parse().unwrap());
    }
    if path.starts_with("/api/") {
        h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }
    tracing::debug!(%method, %path, status = %response.status(), request_id = %id, "request");
    response
}

fn decode_body(headers: &HeaderMap, body: &Bytes) -> ApiResult<Vec<u8>> {
    match headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
    {
        None | Some("identity") => Ok(body.to_vec()),
        Some("gzip") => decompress(body).map_err(|e| {
            if e.to_string().contains("too large") {
                ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "body_too_large",
                    "decompressed body is too large",
                )
            } else {
                ApiError::bad("invalid gzip body")
            }
        }),
        Some(_) => Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_encoding",
            "supported content encodings are gzip and identity",
        )),
    }
}

async fn ingest(State(app): State<App>, headers: HeaderMap, body: Bytes) -> ApiResult<Json<Value>> {
    let cluster = auth::agent_cluster(&app, &headers)?;
    let _permit = app.ingest_limit.try_acquire().map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "overloaded",
            "ingestion is busy",
        )
    })?;
    let data = decode_body(&headers, &body)?;
    let mut batch: Batch =
        serde_json::from_slice(&data).map_err(|e| ApiError::bad(&format!("invalid batch: {e}")))?;
    batch
        .validate_and_bind(&cluster)
        .map_err(|e| ApiError::bad(&e.to_string()))?;
    if let Err(e) = operations::check_disk(&app) {
        app.ext.rejected_batches.fetch_add(1, Ordering::Relaxed);
        return Err(e);
    }
    if let Err(e) = app.storage.write(&batch).await {
        app.ext.failed_batches.fetch_add(1, Ordering::Relaxed);
        return Err(ApiError::storage(e));
    }
    app.ingested
        .fetch_add(batch.len() as u64, Ordering::Relaxed);
    let now = now_ms();
    let expired = |timestamps: Vec<i64>, days: u64| {
        timestamps
            .into_iter()
            .filter(|ts| *ts < now - days as i64 * 86_400_000)
            .count() as u64
    };
    let expired_count = expired(
        batch.logs.iter().map(|l| l.timestamp).collect(),
        app.retention.logs_days,
    ) + expired(
        batch.metrics.iter().map(|m| m.timestamp).collect(),
        app.retention.metrics_days,
    ) + expired(
        batch.events.iter().map(|e| e.timestamp).collect(),
        app.retention.events_days,
    );
    app.ext
        .expired_records
        .fetch_add(expired_count, Ordering::Relaxed);
    app.ext
        .ingested_logs
        .fetch_add(batch.logs.len() as u64, Ordering::Relaxed);
    app.ext
        .ingested_metrics
        .fetch_add(batch.metrics.len() as u64, Ordering::Relaxed);
    app.ext
        .ingested_events
        .fetch_add(batch.events.len() as u64, Ordering::Relaxed);
    for log in batch.logs {
        let _ = app.live.send(log);
    }
    Ok(Json(json!({"accepted":true,"batch_id":batch.batch_id})))
}

async fn heartbeat(
    State(app): State<App>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let cluster = auth::agent_cluster(&app, &headers)?;
    let mut hb: Heartbeat = serde_json::from_slice(&decode_body(&headers, &body)?)
        .map_err(|e| ApiError::bad(&format!("invalid heartbeat: {e}")))?;
    if hb.node.is_empty() || hb.node.len() > 253 {
        return Err(ApiError::bad("invalid node name"));
    }
    hb.cluster_id = cluster;
    hb.timestamp = now_ms();
    let key = serde_json::to_string(&(&hb.cluster_id, &hb.node)).unwrap();
    app.metadata.put("agents", &key, &hb)?;
    Ok(Json(json!({"ok":true})))
}

fn resources_for(app: &App, user: &auth::User) -> ApiResult<Vec<ResourceRecord>> {
    Ok(app
        .metadata
        .list::<ResourceRecord>("resources")?
        .into_iter()
        .map(|(_, r)| r)
        .filter(|r| user.scope.allows(&r.resource))
        .collect())
}

async fn clusters(State(app): State<App>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &headers)?;
    let mut clusters = BTreeSet::new();
    if u.unrestricted() {
        clusters.insert(app.cluster.clone());
    }
    if let Some(c) = &u.scope.cluster_id {
        clusters.insert(c.clone());
    }
    for (_, a) in app.metadata.list::<Heartbeat>("agents")? {
        if u.scope
            .cluster_id
            .as_ref()
            .map(|c| c == &a.cluster_id)
            .unwrap_or(true)
        {
            clusters.insert(a.cluster_id);
        }
    }
    for r in resources_for(&app, &u)? {
        clusters.insert(r.resource.cluster_id);
    }
    Ok(Json(json!(clusters)))
}

async fn resources(
    State(app): State<App>,
    headers: HeaderMap,
    Path(kind): Path<String>,
) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &headers)?;
    let items: Vec<_> = resources_for(&app, &u)?
        .into_iter()
        .filter(|r| kind == "all" || r.kind.eq_ignore_ascii_case(&kind))
        .collect();
    Ok(Json(json!(items)))
}

async fn deleted_resources(State(app): State<App>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &headers)?;
    let mut items: Vec<_> = app
        .metadata
        .list::<pertisk_common::ResourceRecord>("deleted_resources")?
        .into_iter()
        .map(|(_, r)| r)
        .filter(|r| u.scope.allows(&r.resource))
        .collect();
    items.sort_by_key(|r| std::cmp::Reverse(r.details["deleted_at"].as_i64().unwrap_or(0)));
    Ok(Json(json!(items)))
}

async fn resource(
    State(app): State<App>,
    headers: HeaderMap,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &headers)?;
    let r = resources_for(&app, &u)?
        .into_iter()
        .find(|r| r.kind.eq_ignore_ascii_case(&kind) && r.uid == id)
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(json!(r)))
}

async fn stream_logs(State(app): State<App>, headers: HeaderMap) -> ApiResult<Response> {
    let user = auth::current(&app, &headers)?;
    let rx = app.live.subscribe();
    let stream = futures::stream::unfold(
        (rx, app, headers, user),
        |(mut rx, app, headers, _)| async move {
            loop {
                match rx.recv().await {
                    Ok(log) => {
                        // Recheck the session so logout and permission changes stop the stream.
                        let user = auth::current(&app, &headers).ok()?;
                        if user.scope.allows(&log.resource) {
                            let event = Event::default()
                                .event("log")
                                .json_data(&log)
                                .unwrap_or_else(|_| Event::default().comment("encoding error"));
                            return Some((Ok::<_, Infallible>(event), (rx, app, headers, user)));
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        app.ext.stream_dropped.fetch_add(n, Ordering::Relaxed);
                        let event = Event::default().event("lagged").data(n.to_string());
                        let user = auth::current(&app, &headers).ok()?;
                        return Some((Ok(event), (rx, app, headers, user)));
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    );
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

fn alert_reader(app: &App, h: &HeaderMap) -> ApiResult<auth::User> {
    let u = auth::current(app, h)?;
    if !u.unrestricted() {
        return Err(ApiError::forbidden());
    }
    Ok(u)
}

async fn alerts(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Value>> {
    alert_reader(&app, &h)?;
    let rules: Vec<_> = app
        .metadata
        .list::<AlertRule>("alert_rules")?
        .into_iter()
        .map(|(_, v)| v)
        .collect();
    Ok(Json(json!(rules)))
}

async fn active_alerts(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Value>> {
    alert_reader(&app, &h)?;
    let states: Vec<_> = app
        .metadata
        .list::<AlertState>("alert_states")?
        .into_iter()
        .map(|(_, v)| v)
        .filter(|s| matches!(s.status.as_str(), "firing" | "pending"))
        .collect();
    Ok(Json(json!(states)))
}

async fn alert_history(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Value>> {
    alert_reader(&app, &h)?;
    let states: Vec<_> = app
        .metadata
        .list::<AlertState>("alert_history")?
        .into_iter()
        .rev()
        .take(200)
        .map(|(_, v)| v)
        .collect();
    Ok(Json(json!(states)))
}

async fn create_alert(
    State(app): State<App>,
    h: HeaderMap,
    Json(mut r): Json<AlertRule>,
) -> ApiResult<Json<AlertRule>> {
    let u = auth::admin(&app, &h)?;
    r.validate().map_err(|e| ApiError::bad(&e.to_string()))?;
    r.id = uuid::Uuid::new_v4().to_string();
    app.metadata.put("alert_rules", &r.id, &r)?;
    auth::audit(&app, &u.username, &format!("create alert {}", r.id))?;
    Ok(Json(r))
}

async fn update_alert(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(mut r): Json<AlertRule>,
) -> ApiResult<Json<AlertRule>> {
    let u = auth::admin(&app, &h)?;
    r.validate().map_err(|e| ApiError::bad(&e.to_string()))?;
    if app.metadata.get::<AlertRule>("alert_rules", &id)?.is_none() {
        return Err(ApiError::not_found());
    }
    r.id = id;
    app.metadata.put("alert_rules", &r.id, &r)?;
    auth::audit(&app, &u.username, &format!("update alert {}", r.id))?;
    Ok(Json(r))
}

async fn delete_alert(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let u = auth::admin(&app, &h)?;
    if !app.metadata.delete("alert_rules", &id)? {
        return Err(ApiError::not_found());
    }
    app.metadata.delete("alert_states", &id)?;
    app.metadata.delete("alert_notifications", &id)?;
    auth::audit(&app, &u.username, &format!("delete alert {id}"))?;
    Ok(Json(json!({"ok":true})))
}

async fn system(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &h)?;
    let agents: Vec<_> = app
        .metadata
        .list::<Heartbeat>("agents")?
        .into_iter()
        .map(|(_, a)| a)
        .filter(|a| {
            u.scope.namespace.is_none()
                && u.scope
                    .cluster_id
                    .as_ref()
                    .map(|c| c == &a.cluster_id)
                    .unwrap_or(true)
        })
        .collect();
    let healthy = app.storage.health().await.is_ok();
    let mut result = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "database": if healthy {"connected"} else {"unavailable"},
        "agents": agents,
        "http3": app.alt_svc.is_some(),
    });
    if u.role == "admin" {
        result["retention"] = json!({
            "logs_days":app.retention.logs_days,
            "metrics_days":app.retention.metrics_days,
            "events_days":app.retention.events_days
        });
        result["ingested_records"] = json!(app.ingested.load(Ordering::Relaxed));
        result["kubernetes"] = app
            .metadata
            .get::<Value>("system", "kubernetes")?
            .unwrap_or(json!({"connected":false,"disabled":true}));
        result["audit"] = json!(app
            .metadata
            .list::<Value>("audit")?
            .into_iter()
            .rev()
            .take(50)
            .map(|(_, v)| v)
            .collect::<Vec<_>>());
    }
    Ok(Json(result))
}

async fn ready(State(app): State<App>) -> ApiResult<Json<Value>> {
    app.storage.health().await.map_err(ApiError::storage)?;
    Ok(Json(json!({"status":"ready"})))
}

async fn static_files(State(app): State<App>, uri: Uri, req: Request) -> Response {
    if uri.path().starts_with("/api/") || uri.path().starts_with("/health/") {
        return ApiError::not_found().into_response();
    }
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let service = tower_http::services::ServeDir::new(&app.web_dir);
    let response = service.oneshot(req).await.unwrap();
    if response.status() == StatusCode::NOT_FOUND && !uri.path().starts_with("/assets/") {
        match tokio::fs::read(app.web_dir.join("index.html")).await {
            Ok(data) => {
                return ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], data).into_response()
            }
            Err(_) => {
                return (
                    StatusCode::NOT_FOUND,
                    "Frontend is not built. Run npm run build in web/.",
                )
                    .into_response()
            }
        }
    }
    response.map(Body::new)
}

pub fn router(app: App) -> Router {
    Router::new()
        .route(
            "/health/live",
            get(|| async { Json(json!({"status":"live"})) }),
        )
        .route("/health/ready", get(ready))
        .route("/api/v1/auth/status", get(auth::status))
        .route("/api/v1/auth/setup", post(auth::setup))
        .route("/api/v1/auth/login", post(auth::login))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/api/v1/auth/me", get(auth::me))
        .route("/api/v1/users", get(auth::users).post(auth::create_user))
        .route(
            "/api/v1/users/{username}",
            put(auth::update_user).delete(auth::delete_user),
        )
        .route("/api/v1/tokens", get(auth::tokens).post(auth::create_token))
        .route(
            "/api/v1/tokens/initial",
            get(auth::initial_token).delete(auth::revoke_initial_token),
        )
        .route("/api/v1/tokens/{id}", delete(auth::delete_token))
        .route(
            "/api/v1/users/{username}/sessions",
            delete(auth::revoke_user_sessions),
        )
        .route("/api/v1/ingest", post(ingest))
        .route("/api/v1/agents/heartbeat", post(heartbeat))
        .route("/api/v1/clusters", get(clusters))
        .route("/api/v1/deleted-resources", get(deleted_resources))
        .route("/api/v1/resources/{kind}", get(resources))
        .route("/api/v1/resources/{kind}/{id}", get(resource))
        .route("/api/v1/metrics/query", post(queries::metrics))
        .route("/api/v1/metrics/names", get(queries::names))
        .route("/api/v1/performance", post(queries::performance))
        .route("/api/v1/logs/search", post(queries::logs))
        .route("/api/v1/logs/stream", get(stream_logs))
        .route("/api/v1/events", get(queries::events))
        .route("/api/v1/alerts", get(alerts).post(create_alert))
        .route("/api/v1/alerts/active", get(active_alerts))
        .route("/api/v1/alerts/history", get(alert_history))
        .route(
            "/api/v1/alerts/{id}",
            put(update_alert).delete(delete_alert),
        )
        .route("/api/v1/system", get(system))
        .route("/api/v1/openapi.json", get(openapi::serve))
        .merge(dashboards::routes())
        .merge(operations::routes())
        .fallback(static_files)
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn_with_state(
            app.clone(),
            common_middleware,
        ))
        .with_state(app)
}

async fn serve_tcp(
    listener: tokio::net::TcpListener,
    app: Router,
    tls: Option<rustls::ServerConfig>,
) -> Result<()> {
    let acceptor = tls.map(|mut t| {
        t.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        tokio_rustls::TlsAcceptor::from(Arc::new(t))
    });
    let limit = Arc::new(Semaphore::new(1024));
    loop {
        let (stream, _) = listener.accept().await?;
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            continue;
        };
        let app = app.clone();
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let service = hyper_util::service::TowerToHyperService::new(app);
            let builder =
                hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());
            if let Some(acceptor) = acceptor {
                if let Ok(Ok(tls)) =
                    tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await
                {
                    let _ = builder
                        .serve_connection(hyper_util::rt::TokioIo::new(tls), service)
                        .await;
                }
            } else {
                let _ = builder
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                    .await;
            }
        });
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    pertisk_common::transport::install_crypto();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--generate-openapi"] {
        println!("{}", openapi::render());
        return Ok(());
    }
    if args.len() == 2 && args[0] == "disk-monitor" {
        return disk_monitor::serve(&args[1]).await;
    }
    let (c, command) = Config::load_with_command()?;
    let mut allowed = vec![
        "GREPTIME_DISK_URL",
        "LISTEN",
        "INGRESS_HTTP_LISTEN",
        "QUIC_LISTEN",
        "TLS_CERT",
        "TLS_KEY",
        "DATA_DIR",
        "WEB_DIR",
        "GREPTIME_URL",
        "GREPTIME_USER",
        "GREPTIME_PASSWORD",
        "CLUSTER_ID",
        "INGEST_TOKEN",
        "SETUP_TOKEN",
        "KUBERNETES",
        "ALERT_WEBHOOK",
        "LOG_RETENTION_DAYS",
        "METRIC_RETENTION_DAYS",
        "EVENT_RETENTION_DAYS",
        "GREPTIME_DATA_DIR",
        "GREPTIME_RETRIES",
        "GREPTIME_TIMEOUT_SECONDS",
        "GREPTIME_USER_FILE",
        "GREPTIME_PASSWORD_FILE",
        "ROLLUP_RETENTION_DAYS",
        "ROLLUP_INTERVAL_SECONDS",
        "BACKUP_DIR",
        "BACKUP_TIMEOUT_SECONDS",
        "MIN_FREE_DISK_MB",
        "METRICS_TOKEN",
        "METRICS_TOKEN_FILE",
    ];
    allowed.extend_from_slice(pertisk_alerts::notify::CONFIG_KEYS);
    c.validate_keys(&allowed)?;

    if let Some((name, Some(path))) = &command {
        if name == "verify-backup" {
            let m = pertisk_storage::backup::verify(std::path::Path::new(path))?;
            println!("{}", serde_json::to_string_pretty(&m)?);
            return Ok(());
        }
    }

    let listen: SocketAddr = c
        .or("LISTEN", "127.0.0.1:8080")
        .parse()
        .context("invalid PERTISK_LISTEN")?;
    let quic_listen: SocketAddr = match c.get("QUIC_LISTEN") {
        Some(v) => v.parse().context("invalid PERTISK_QUIC_LISTEN")?,
        None => listen,
    };
    let tls = match (c.get("TLS_CERT"), c.get("TLS_KEY")) {
        (Some(cert), Some(key)) => Some(pertisk_common::transport::server_tls(&cert, &key)?),
        (None, None) => None,
        _ => anyhow::bail!("PERTISK_TLS_CERT and PERTISK_TLS_KEY must be set together"),
    };
    ensure!(
        tls.is_some() || listen.ip().is_loopback(),
        "TLS is required when listening on a non-loopback address"
    );
    let ingress_listen: Option<SocketAddr> = match c.get("INGRESS_HTTP_LISTEN") {
        Some(v) => Some(v.parse().context("invalid PERTISK_INGRESS_HTTP_LISTEN")?),
        None => None,
    };
    if let Some(addr) = ingress_listen {
        ensure!(
            addr.port() != listen.port(),
            "PERTISK_INGRESS_HTTP_LISTEN must use a different port from PERTISK_LISTEN"
        );
    }
    let notifier = Arc::new(pertisk_alerts::notify::Notifier::from_config(&c)?);
    let retries = match c.get("GREPTIME_RETRIES") {
        Some(v) => v
            .parse::<u32>()
            .context("PERTISK_GREPTIME_RETRIES must be an integer between 0 and 10")?,
        None => 3,
    };
    ensure!(
        retries <= 10,
        "PERTISK_GREPTIME_RETRIES must be between 0 and 10"
    );
    let timeout_seconds = c.number("GREPTIME_TIMEOUT_SECONDS", 20)?;
    ensure!(
        timeout_seconds <= 300,
        "PERTISK_GREPTIME_TIMEOUT_SECONDS cannot exceed 300"
    );
    let rollup_days = c.number("ROLLUP_RETENTION_DAYS", 90)?;
    ensure!(
        rollup_days <= 3650,
        "PERTISK_ROLLUP_RETENTION_DAYS cannot exceed 3650"
    );
    let rollup_interval = c.number("ROLLUP_INTERVAL_SECONDS", 60)?;
    let backup_timeout = c.number("BACKUP_TIMEOUT_SECONDS", 30)?;
    let min_free_mb = c.number("MIN_FREE_DISK_MB", 256)?;
    let min_free_bytes = min_free_mb
        .checked_mul(1024 * 1024)
        .context("PERTISK_MIN_FREE_DISK_MB is too large")?;
    let greptime_data_dir = c.get("GREPTIME_DATA_DIR").map(PathBuf::from);
    if let Some(path) = &greptime_data_dir {
        ensure!(
            path.is_dir(),
            "PERTISK_GREPTIME_DATA_DIR must be an existing directory: {}",
            path.display()
        );
    }
    let metrics_token = pertisk_alerts::notify::secret(&c, "METRICS_TOKEN")?;
    if let Some(t) = &metrics_token {
        ensure!(
            t.len() >= 16,
            "PERTISK_METRICS_TOKEN must contain at least 16 characters"
        );
    }

    let data_dir = PathBuf::from(c.or("DATA_DIR", ".data/server"));
    std::fs::create_dir_all(&data_dir)?;
    let metadata = Arc::new(Metadata::open(&data_dir.join("metadata.redb"))?);
    let retention = Retention {
        logs_days: c.number("LOG_RETENTION_DAYS", 7)?,
        metrics_days: c.number("METRIC_RETENTION_DAYS", 15)?,
        events_days: c.number("EVENT_RETENTION_DAYS", 14)?,
    };
    ensure!(
        [
            retention.logs_days,
            retention.metrics_days,
            retention.events_days
        ]
        .iter()
        .all(|d| *d <= 3650),
        "retention cannot exceed 3650 days"
    );
    let db_auth = match (
        pertisk_alerts::notify::secret(&c, "GREPTIME_USER")?,
        pertisk_alerts::notify::secret(&c, "GREPTIME_PASSWORD")?,
    ) {
        (Some(u), Some(p)) => Some((u, p)),
        (None, None) => None,
        _ => anyhow::bail!(
            "PERTISK_GREPTIME_USER and PERTISK_GREPTIME_PASSWORD must be set together"
        ),
    };
    let database = Arc::new(Greptime::with_options(
        &c.or("GREPTIME_URL", "http://127.0.0.1:4000"),
        db_auth,
        retention.clone(),
        pertisk_storage::StorageOptions {
            retries,
            timeout_seconds,
            rollup_days,
        },
    )?);
    database.attach_gate(metadata.gate.clone());
    if let Some((name, Some(path))) = &command {
        ensure!(name == "restore", "unknown command");
        let manifest =
            pertisk_storage::backup::restore(&database, &metadata, std::path::Path::new(path))
                .await?;
        println!("Restored backup {}", manifest.id);
        return Ok(());
    }
    let storage: Arc<dyn TelemetryStore> = database.clone();
    if let Err(e) = storage.health().await {
        tracing::warn!("GreptimeDB is not ready; requests will retry: {e:#}");
    }
    let ingest_token = c.get("INGEST_TOKEN");
    if let Some(t) = &ingest_token {
        ensure!(
            t.len() >= 16,
            "PERTISK_INGEST_TOKEN must contain at least 16 characters"
        );
    }
    let setup_token = if metadata.count("users")? == 0 {
        let t = auth::initial_setup_token(&data_dir, c.get("SETUP_TOKEN"))?;
        tracing::info!(
            "Initial administrator setup required; read the setup token from {}",
            data_dir.join("setup-token").display()
        );
        Some(t)
    } else {
        None
    };
    let cluster = c.or("CLUSTER_ID", "default");
    let (live, _) = broadcast::channel(1024);
    let mut ext = operations::Extensions::new(&data_dir);
    ext.greptime_data_dir = greptime_data_dir;
    ext.backup_dir = c
        .get("BACKUP_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir.join("backups"));
    // Remove incomplete backups left behind if the previous server process stopped.
    if let Ok(entries) = std::fs::read_dir(&ext.backup_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(id) = name.strip_prefix(".partial-") {
                let recognized = id.split_once('-').is_some_and(|(timestamp, suffix)| {
                    !timestamp.is_empty()
                        && timestamp.bytes().all(|b| b.is_ascii_digit())
                        && uuid::Uuid::parse_str(suffix).is_ok()
                });
                if recognized && entry.file_type().is_ok_and(|t| t.is_dir()) {
                    if let Err(e) = std::fs::remove_dir_all(entry.path()) {
                        tracing::warn!("Could not remove incomplete backup {name}: {e}");
                    }
                }
            }
        }
    }
    ext.min_free_bytes = min_free_bytes;
    if let Some(url) = c.get("GREPTIME_DISK_URL") {
        ensure!(
            ext.greptime_data_dir.is_none(),
            "set only one of PERTISK_GREPTIME_DATA_DIR and PERTISK_GREPTIME_DISK_URL"
        );
        let password = pertisk_alerts::notify::secret(&c, "GREPTIME_PASSWORD")?
            .context("PERTISK_GREPTIME_DISK_URL requires PERTISK_GREPTIME_PASSWORD")?;
        let monitor = disk_monitor::RemoteDisk::new(url, &password, min_free_bytes)?;
        monitor.start().await;
        ext.remote_disk = Some(monitor);
    }
    ext.backup_timeout = Duration::from_secs(backup_timeout);
    ext.metrics_token = metrics_token;
    ext.notifier = notifier.clone();
    let app = App {
        metadata: metadata.clone(),
        storage: storage.clone(),
        cluster: cluster.clone(),
        ingest_token,
        data_dir,
        secure_cookies: tls.is_some(),
        setup_token: Arc::new(Mutex::new(setup_token)),
        auth_lock: Arc::new(Mutex::new(())),
        login_attempts: Arc::new(Mutex::new(vec![])),
        dummy_password: auth::password_hash(&auth::random_token())?,
        live,
        ingest_limit: Arc::new(Semaphore::new(16)),
        query_limit: Arc::new(Semaphore::new(32)),
        ingested: Arc::new(AtomicU64::new(0)),
        retention,
        web_dir: PathBuf::from(c.or("WEB_DIR", "web/dist")),
        alt_svc: if tls.is_some() {
            Some(format!("h3=\":{}\"; ma=86400", quic_listen.port()))
        } else {
            None
        },
        ext: Arc::new(ext),
        content_lock: Arc::new(Mutex::new(())),
    };
    if c.flag("KUBERNETES")? {
        tokio::spawn(pertisk_kube_watcher::run(
            cluster,
            metadata.clone(),
            storage.clone(),
        ));
    }
    tokio::spawn(pertisk_alerts::run_with_notifier(
        metadata, storage, notifier,
    ));
    let background_ext = app.ext.clone();
    tokio::spawn(async move {
        loop {
            if let Err(e) = database.ensure_prom().await {
                tracing::warn!("PromQL data migration failed: {e:#}");
            }
            if let Err(e) = database.run_rollups().await {
                background_ext
                    .rollup_failures
                    .fetch_add(1, Ordering::Relaxed);
                tracing::warn!("Metric rollup failed: {e:#}");
            }
            tokio::time::sleep(Duration::from_secs(rollup_interval)).await;
        }
    });

    let router = router(app);
    let listener = tokio::net::TcpListener::bind(listen).await?;
    tracing::info!(
        "Server listening on {} ({})",
        listen,
        if tls.is_some() { "HTTPS" } else { "local HTTP" }
    );
    let quic = if let Some(t) = &tls {
        let endpoint = pertisk_common::transport::quic_endpoint(quic_listen, t.clone())?;
        tracing::info!("HTTP/3 listening on UDP {}", endpoint.local_addr()?);
        tokio::spawn(pertisk_common::transport::serve_h3(
            endpoint.clone(),
            router.clone(),
        ));
        Some(endpoint)
    } else {
        None
    };
    let ingress = if let Some(addr) = ingress_listen {
        let ingress_listener = tokio::net::TcpListener::bind(addr).await?;
        tracing::info!("Ingress HTTP listening on {}", addr);
        // The ingress controller advertises its own public HTTP/3 endpoint.
        let ingress_router = router.clone().layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async move {
                response.headers_mut().remove("alt-svc");
                response
            },
        ));
        Some(tokio::spawn(serve_tcp(
            ingress_listener,
            ingress_router,
            None,
        )))
    } else {
        None
    };
    let ingress_finished = async {
        if let Some(task) = ingress {
            match task.await {
                Ok(r) => r,
                Err(e) => Err(anyhow::anyhow!("Ingress HTTP listener failed: {e}")),
            }
        } else {
            std::future::pending::<Result<()>>().await
        }
    };
    let result = tokio::select! {
        r = serve_tcp(listener, router, tls) => r,
        r = ingress_finished => r,
        _ = shutdown() => Ok(()),
    };
    if let Some(q) = quic {
        q.close(0u32.into(), b"shutdown");
        let _ = tokio::time::timeout(Duration::from_secs(2), q.wait_idle()).await;
    }
    result
}

pub(crate) async fn shutdown() {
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
