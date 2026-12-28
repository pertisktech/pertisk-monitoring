use crate::{auth, ApiError, ApiResult, App};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use pertisk_common::{now_ms, Query};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn shared() -> String {
    "shared".into()
}
fn private() -> String {
    "private".into()
}
fn line() -> String {
    "line".into()
}
fn logs_kind() -> String {
    "logs".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WidgetLayout {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Widget {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(rename = "type", default = "line")]
    pub kind: String,
    #[serde(default)]
    pub metric: String,
    #[serde(default)]
    pub aggregation: Option<String>,
    pub layout: WidgetLayout,
    #[serde(default)]
    pub filters: Option<Query>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dashboard {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub metrics: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "shared")]
    pub visibility: String,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub shared_with: Vec<String>,
    #[serde(default)]
    pub widgets: Vec<Widget>,
}

fn visible(u: &auth::User, owner: Option<&str>, visibility: &str, shared_with: &[String]) -> bool {
    visibility == "shared"
        || owner == Some(u.username.as_str())
        || shared_with.iter().any(|s| s == &u.username)
}

fn editable(u: &auth::User, owner: Option<&str>, visibility: &str) -> bool {
    if !matches!(u.role.as_str(), "admin" | "editor") {
        return false;
    }
    match owner {
        Some(o) if o == u.username => true,
        _ => visibility == "shared" && (owner.is_none() || u.role == "admin"),
    }
}

fn validate_sharing(app: &App, visibility: &str, users: &[String]) -> ApiResult<()> {
    if !matches!(visibility, "private" | "shared") {
        return Err(ApiError::bad("visibility must be private or shared"));
    }
    if users.len() > 100 {
        return Err(ApiError::bad("at most 100 users can be specified"));
    }
    for name in users {
        if app.metadata.get::<auth::User>("users", name)?.is_none() {
            return Err(ApiError::bad(&format!("unknown user: {name}")));
        }
    }
    Ok(())
}

fn validate(app: &App, d: &mut Dashboard) -> ApiResult<()> {
    if d.name.trim().is_empty() || d.name.len() > 200 || d.metrics.len() > 24 {
        return Err(ApiError::bad(
            "dashboard requires a name and at most 24 metrics",
        ));
    }
    if d.description.len() > 2000 {
        return Err(ApiError::bad("dashboard description is too long"));
    }
    if d.widgets.len() > 48 {
        return Err(ApiError::bad("dashboard can contain at most 48 widgets"));
    }
    validate_sharing(app, &d.visibility, &d.shared_with)?;
    let mut ids = BTreeSet::new();
    for w in &mut d.widgets {
        if w.id.is_empty() {
            w.id = uuid::Uuid::new_v4().to_string();
        }
        if w.id.len() > 100 || !ids.insert(w.id.clone()) {
            return Err(ApiError::bad(
                "widget IDs must be unique and at most 100 characters",
            ));
        }
        if w.title.len() > 200 || w.metric.len() > 256 {
            return Err(ApiError::bad("widget title or metric is too long"));
        }
        if !matches!(
            w.kind.as_str(),
            "line" | "area" | "bar" | "histogram" | "gauge" | "stat" | "heatmap" | "table"
        ) {
            return Err(ApiError::bad("unsupported widget type"));
        }
        if let Some(a) = &w.aggregation {
            if !matches!(a.as_str(), "avg" | "sum" | "min" | "max" | "rate") {
                return Err(ApiError::bad("unsupported widget aggregation"));
            }
        }
        let l = &w.layout;
        if l.w == 0
            || l.h == 0
            || l.w > 12
            || l.x.checked_add(l.w).map(|v| v > 12).unwrap_or(true)
            || l.h > 24
            || l.y > 1000
        {
            return Err(ApiError::bad(
                "widget layout must fit a 12-column grid with height between 1 and 24",
            ));
        }
        if let Some(f) = &w.filters {
            pertisk_storage::validate_query(f).map_err(|e| ApiError::bad(&e.to_string()))?;
        }
    }
    Ok(())
}

fn parse(v: Value) -> ApiResult<Dashboard> {
    serde_json::from_value(v).map_err(|e| ApiError::bad(&format!("invalid dashboard: {e}")))
}

fn load(app: &App, id: &str) -> ApiResult<Dashboard> {
    app.metadata
        .get("dashboards", id)?
        .ok_or_else(ApiError::not_found)
}

fn readable(app: &App, u: &auth::User, id: &str) -> ApiResult<Dashboard> {
    let d = load(app, id)?;
    if visible(u, d.owner.as_deref(), &d.visibility, &d.shared_with) {
        Ok(d)
    } else {
        Err(ApiError::not_found())
    }
}

fn writable(app: &App, u: &auth::User, id: &str) -> ApiResult<Dashboard> {
    let d = readable(app, u, id)?;
    if editable(u, d.owner.as_deref(), &d.visibility) {
        Ok(d)
    } else {
        Err(ApiError::forbidden())
    }
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/v1/dashboards", get(list).post(create))
        .route("/api/v1/dashboards/import", post(import))
        .route(
            "/api/v1/dashboards/{id}",
            get(one).put(update).delete(remove),
        )
        .route("/api/v1/dashboards/{id}/duplicate", post(duplicate))
        .route("/api/v1/dashboards/{id}/export", get(export))
        .route(
            "/api/v1/saved-searches",
            get(list_searches).post(create_search),
        )
        .route(
            "/api/v1/saved-searches/{id}",
            get(get_search).put(update_search).delete(delete_search),
        )
}

async fn list(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Vec<Dashboard>>> {
    let u = auth::current(&app, &h)?;
    Ok(Json(
        app.metadata
            .list::<Dashboard>("dashboards")?
            .into_iter()
            .map(|(_, d)| d)
            .filter(|d| visible(&u, d.owner.as_deref(), &d.visibility, &d.shared_with))
            .collect(),
    ))
}

async fn one(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Dashboard>> {
    let u = auth::current(&app, &h)?;
    Ok(Json(readable(&app, &u, &id)?))
}

fn store_new(
    app: &App,
    u: &auth::User,
    mut d: Dashboard,
    action: &str,
) -> ApiResult<Json<Dashboard>> {
    validate(app, &mut d)?;
    d.id = uuid::Uuid::new_v4().to_string();
    d.owner = Some(u.username.clone());
    app.metadata.put("dashboards", &d.id, &d)?;
    auth::audit(app, &u.username, &format!("{action} dashboard {}", d.id))?;
    Ok(Json(d))
}

async fn create(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> ApiResult<Json<Dashboard>> {
    let u = auth::editor(&app, &h)?;
    store_new(&app, &u, parse(v)?, "create")
}

#[derive(Serialize, Deserialize)]
struct DashboardExport {
    format: String,
    version: u32,
    dashboard: Dashboard,
}

async fn import(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> ApiResult<Json<Dashboard>> {
    let u = auth::editor(&app, &h)?;
    let mut d = if v.get("format").is_some() {
        let e: DashboardExport = serde_json::from_value(v)
            .map_err(|e| ApiError::bad(&format!("invalid dashboard export: {e}")))?;
        if e.format != "pertisk-dashboard" || e.version != 1 {
            return Err(ApiError::bad("unsupported dashboard export format"));
        }
        e.dashboard
    } else {
        parse(v)?
    };
    // Imported dashboards never inherit access grants from another installation.
    d.shared_with.clear();
    store_new(&app, &u, d, "import")
}

async fn update(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(v): Json<Value>,
) -> ApiResult<Json<Dashboard>> {
    let u = auth::editor(&app, &h)?;
    let _guard = app.content_lock.lock().await;
    let old = writable(&app, &u, &id)?;
    let incoming = v
        .as_object()
        .ok_or_else(|| ApiError::bad("dashboard must be a JSON object"))?;
    let mut merged = serde_json::to_value(&old).map_err(|e| ApiError::internal(e.into()))?;
    for (k, value) in incoming {
        merged[k] = value.clone();
    }
    let mut d = parse(merged)?;
    validate(&app, &mut d)?;
    d.id = id;
    d.owner = old.owner.clone();
    // Only the owner may change who can access an owned dashboard.
    if old.owner.as_deref() != Some(u.username.as_str())
        && (d.visibility != old.visibility || d.shared_with != old.shared_with)
    {
        if old.owner.is_none() && u.role == "admin" {
            d.owner = Some(u.username.clone());
        } else {
            return Err(ApiError::forbidden());
        }
    }
    app.metadata.put("dashboards", &d.id, &d)?;
    auth::audit(&app, &u.username, &format!("update dashboard {}", d.id))?;
    Ok(Json(d))
}

async fn remove(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let u = auth::editor(&app, &h)?;
    let _guard = app.content_lock.lock().await;
    writable(&app, &u, &id)?;
    app.metadata.delete("dashboards", &id)?;
    auth::audit(&app, &u.username, &format!("delete dashboard {id}"))?;
    Ok(Json(json!({"ok":true})))
}

async fn duplicate(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Dashboard>> {
    let u = auth::editor(&app, &h)?;
    let mut d = readable(&app, &u, &id)?;
    let mut name = d.name.clone();
    while name.len() > 190 {
        name.pop();
    }
    d.name = format!("{name} (copy)");
    d.visibility = private();
    d.shared_with.clear();
    store_new(&app, &u, d, "duplicate")
}

async fn export(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<DashboardExport>> {
    let u = auth::current(&app, &h)?;
    let mut dashboard = readable(&app, &u, &id)?;
    dashboard.owner = None;
    dashboard.shared_with.clear();
    Ok(Json(DashboardExport {
        format: "pertisk-dashboard".into(),
        version: 1,
        dashboard,
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSearch {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default = "logs_kind")]
    pub kind: String,
    #[serde(default)]
    pub query: Query,
    #[serde(default = "private")]
    pub visibility: String,
    #[serde(default)]
    pub shared_with: Vec<String>,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

fn validate_search(app: &App, u: &auth::User, s: &SavedSearch) -> ApiResult<()> {
    if s.name.trim().is_empty() || s.name.len() > 200 {
        return Err(ApiError::bad("saved search requires a name"));
    }
    if !matches!(s.kind.as_str(), "logs" | "metrics" | "events") {
        return Err(ApiError::bad(
            "saved search kind must be logs, metrics, or events",
        ));
    }
    pertisk_storage::validate_query(&s.query).map_err(|e| ApiError::bad(&e.to_string()))?;
    validate_sharing(app, &s.visibility, &s.shared_with)?;
    if (s.visibility == "shared" || !s.shared_with.is_empty())
        && !matches!(u.role.as_str(), "admin" | "editor")
    {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

fn search_readable(app: &App, u: &auth::User, id: &str) -> ApiResult<SavedSearch> {
    let s: SavedSearch = app
        .metadata
        .get("saved_searches", id)?
        .ok_or_else(ApiError::not_found)?;
    if visible(u, Some(&s.owner), &s.visibility, &s.shared_with) {
        Ok(s)
    } else {
        Err(ApiError::not_found())
    }
}

async fn list_searches(State(app): State<App>, h: HeaderMap) -> ApiResult<Json<Vec<SavedSearch>>> {
    let u = auth::current(&app, &h)?;
    Ok(Json(
        app.metadata
            .list::<SavedSearch>("saved_searches")?
            .into_iter()
            .map(|(_, s)| s)
            .filter(|s| visible(&u, Some(&s.owner), &s.visibility, &s.shared_with))
            .collect(),
    ))
}

async fn get_search(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<SavedSearch>> {
    let u = auth::current(&app, &h)?;
    Ok(Json(search_readable(&app, &u, &id)?))
}

async fn create_search(
    State(app): State<App>,
    h: HeaderMap,
    Json(mut s): Json<SavedSearch>,
) -> ApiResult<Json<SavedSearch>> {
    let u = auth::current(&app, &h)?;
    validate_search(&app, &u, &s)?;
    let _guard = app.content_lock.lock().await;
    let count = app
        .metadata
        .list::<SavedSearch>("saved_searches")?
        .iter()
        .filter(|(_, x)| x.owner == u.username)
        .count();
    if count >= 200 {
        return Err(ApiError::bad(
            "at most 200 saved searches are allowed per user",
        ));
    }
    s.id = uuid::Uuid::new_v4().to_string();
    s.owner = u.username.clone();
    s.created_at = now_ms();
    s.updated_at = s.created_at;
    app.metadata.put("saved_searches", &s.id, &s)?;
    auth::audit(&app, &u.username, &format!("create saved search {}", s.id))?;
    Ok(Json(s))
}

async fn update_search(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(v): Json<Value>,
) -> ApiResult<Json<SavedSearch>> {
    let u = auth::current(&app, &h)?;
    let _guard = app.content_lock.lock().await;
    let old = search_readable(&app, &u, &id)?;
    if old.owner != u.username {
        return Err(ApiError::forbidden());
    }
    let incoming = v
        .as_object()
        .ok_or_else(|| ApiError::bad("saved search must be a JSON object"))?;
    let mut merged = serde_json::to_value(&old).map_err(|e| ApiError::internal(e.into()))?;
    for (k, value) in incoming {
        merged[k] = value.clone();
    }
    let mut s: SavedSearch = serde_json::from_value(merged)
        .map_err(|e| ApiError::bad(&format!("invalid saved search: {e}")))?;
    validate_search(&app, &u, &s)?;
    s.id = id;
    s.owner = old.owner;
    s.created_at = old.created_at;
    s.updated_at = now_ms();
    app.metadata.put("saved_searches", &s.id, &s)?;
    auth::audit(&app, &u.username, &format!("update saved search {}", s.id))?;
    Ok(Json(s))
}

async fn delete_search(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let u = auth::current(&app, &h)?;
    let _guard = app.content_lock.lock().await;
    let s = search_readable(&app, &u, &id)?;
    if s.owner != u.username && !(u.role == "admin" && s.visibility == "shared") {
        return Err(ApiError::forbidden());
    }
    app.metadata.delete("saved_searches", &id)?;
    auth::audit(&app, &u.username, &format!("delete saved search {id}"))?;
    Ok(Json(json!({"ok":true})))
}
