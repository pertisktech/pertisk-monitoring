mod auth;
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
use serde::{Deserialize, Serialize};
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
                let host = req
                    .headers()
                    .get(header::HOST)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                origin
                    .to_str()
                    .ok()
                    .and_then(|o| o.split_once("://").map(|(_, h)| h == host))
                    .unwrap_or(false)
            }
        };
        if !csrf || !origin_ok {
            response = Some(
                ApiError::new(StatusCode::FORBIDDEN, "csrf", "request verification failed")
                    .into_response(),
            );
        }
    }

    let mut response = match response {
        Some(r) => r,
        None => next.run(req).await,
    };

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
    if let Some(free) = disk_free(&app.data_dir) {
        if free < 256 * 1024 * 1024 {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "disk_full",
                "server disk space is low",
            ));
        }
    }
    app.storage.write(&batch).await.map_err(ApiError::storage)?;
    app.ingested
        .fetch_add(batch.len() as u64, Ordering::Relaxed);
    for log in batch.logs {
        let _ = app.live.send(log);
    }
    Ok(Json(json!({"accepted":true,"batch_id":batch.batch_id})))
}

fn disk_free(path: &std::path::Path) -> Option<u64> {
    let path = path.canonicalize().ok()?;
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| d.available_space())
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dashboard {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub metrics: Vec<String>,
}

async fn dashboards(State(app): State<App>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    auth::current(&app, &headers)?;
    let items: Vec<Dashboard> = app
        .metadata
        .list::<Dashboard>("dashboards")?
        .into_iter()
        .map(|(_, d)| d)
        .collect();
    Ok(Json(json!(items)))
}

fn validate_dashboard(d: &Dashboard) -> ApiResult<()> {
    if d.name.trim().is_empty() || d.name.len() > 200 || d.metrics.len() > 24 {
        return Err(ApiError::bad(
            "dashboard requires a name and at most 24 metrics",
        ));
    }
    Ok(())
}

async fn create_dashboard(
    State(app): State<App>,
    headers: HeaderMap,
    Json(mut d): Json<Dashboard>,
) -> ApiResult<Json<Dashboard>> {
    let u = auth::editor(&app, &headers)?;
    validate_dashboard(&d)?;
    d.id = uuid::Uuid::new_v4().to_string();
    app.metadata.put("dashboards", &d.id, &d)?;
    auth::audit(&app, &u.username, &format!("create dashboard {}", d.id))?;
    Ok(Json(d))
}

async fn update_dashboard(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(mut d): Json<Dashboard>,
) -> ApiResult<Json<Dashboard>> {
    let u = auth::editor(&app, &headers)?;
    validate_dashboard(&d)?;
    if app.metadata.get::<Dashboard>("dashboards", &id)?.is_none() {
        return Err(ApiError::not_found());
    }
    d.id = id;
    app.metadata.put("dashboards", &d.id, &d)?;
    auth::audit(&app, &u.username, &format!("update dashboard {}", d.id))?;
    Ok(Json(d))
}

async fn delete_dashboard(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let u = auth::editor(&app, &headers)?;
    if !app.metadata.delete("dashboards", &id)? {
        return Err(ApiError::not_found());
    }
    auth::audit(&app, &u.username, &format!("delete dashboard {id}"))?;
    Ok(Json(json!({"ok":true})))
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
        .route("/api/v1/users/{username}", delete(auth::delete_user))
        .route("/api/v1/tokens", get(auth::tokens).post(auth::create_token))
        .route("/api/v1/tokens/{id}", delete(auth::delete_token))
        .route("/api/v1/ingest", post(ingest))
        .route("/api/v1/agents/heartbeat", post(heartbeat))
        .route("/api/v1/clusters", get(clusters))
        .route("/api/v1/resources/{kind}", get(resources))
        .route("/api/v1/resources/{kind}/{id}", get(resource))
        .route("/api/v1/metrics/query", post(queries::metrics))
        .route("/api/v1/metrics/names", get(queries::names))
        .route("/api/v1/performance", post(queries::performance))
        .route("/api/v1/logs/search", post(queries::logs))
        .route("/api/v1/logs/stream", get(stream_logs))
        .route("/api/v1/events", get(queries::events))
        .route("/api/v1/dashboards", get(dashboards).post(create_dashboard))
        .route(
            "/api/v1/dashboards/{id}",
            put(update_dashboard).delete(delete_dashboard),
        )
        .route("/api/v1/alerts", get(alerts).post(create_alert))
        .route("/api/v1/alerts/active", get(active_alerts))
        .route("/api/v1/alerts/history", get(alert_history))
        .route(
            "/api/v1/alerts/{id}",
            put(update_alert).delete(delete_alert),
        )
        .route("/api/v1/system", get(system))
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
    let c = Config::load()?;
    c.validate_keys(&[
        "LISTEN",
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
    ])?;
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
    let db_auth = match (c.get("GREPTIME_USER"), c.get("GREPTIME_PASSWORD")) {
        (Some(u), Some(p)) => Some((u, p)),
        (None, None) => None,
        _ => anyhow::bail!(
            "PERTISK_GREPTIME_USER and PERTISK_GREPTIME_PASSWORD must be set together"
        ),
    };
    let storage: Arc<dyn TelemetryStore> = Arc::new(Greptime::new(
        &c.or("GREPTIME_URL", "http://127.0.0.1:4000"),
        db_auth,
        retention.clone(),
    )?);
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
    };
    if c.flag("KUBERNETES")? {
        tokio::spawn(pertisk_kube_watcher::run(
            cluster,
            metadata.clone(),
            storage.clone(),
        ));
    }
    let webhook = c.get("ALERT_WEBHOOK");
    if let Some(w) = &webhook {
        ensure!(
            w.starts_with("https://") || w.starts_with("http://"),
            "PERTISK_ALERT_WEBHOOK must be an HTTP or HTTPS URL"
        );
    }
    tokio::spawn(pertisk_alerts::run(metadata, storage, webhook));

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
    let result = tokio::select! {
        r = serve_tcp(listener, router, tls) => r,
        _ = shutdown() => Ok(()),
    };
    if let Some(q) = quic {
        q.close(0u32.into(), b"shutdown");
        let _ = tokio::time::timeout(Duration::from_secs(2), q.wait_idle()).await;
    }
    result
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
