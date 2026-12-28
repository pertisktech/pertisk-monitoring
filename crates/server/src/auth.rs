use crate::{ApiError, ApiResult, App};
use anyhow::Result;
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use pertisk_common::{hash, now_ms, write_private};
use pertisk_storage::Scope;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::json;
use subtle::ConstantTimeEq;

const SESSION_MS: i64 = 12 * 3600 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub username: String,
    pub password_hash: String,
    pub role: String,
    #[serde(default)]
    pub scope: Scope,
}

impl User {
    pub fn public(&self) -> serde_json::Value {
        json!({"username": self.username, "role": self.role, "scope": self.scope})
    }
    pub fn unrestricted(&self) -> bool {
        self.scope.cluster_id.is_none() && self.scope.namespace.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session {
    username: String,
    expires: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentToken {
    pub id: String,
    pub name: String,
    pub cluster_id: String,
    pub token_hash: String,
    pub created: i64,
}

pub fn random_token() -> String {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    b.iter().map(|v| format!("{v:02x}")).collect()
}

pub fn equal(a: &str, b: &str) -> bool {
    let a = hash(a);
    let b = hash(b);
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

pub fn password_hash(password: &str) -> Result<String> {
    anyhow::ensure!(
        password.len() >= 12 && password.len() <= 256,
        "password must contain between 12 and 256 characters"
    );
    let salt = SaltString::generate(&mut OsRng);
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_string())
}

fn verify_password(password: &str, encoded: &str) -> bool {
    PasswordHash::new(encoded)
        .map(|p| {
            Argon2::default()
                .verify_password(password.as_bytes(), &p)
                .is_ok()
        })
        .unwrap_or(false)
}

fn session_token(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        if let Ok(s) = value.to_str() {
            for part in s.split(';') {
                if let Some(v) = part.trim().strip_prefix("pertisk_session=") {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

pub fn current(app: &App, headers: &HeaderMap) -> ApiResult<User> {
    let token = session_token(headers).ok_or_else(ApiError::unauthorized)?;
    let session: Session = app
        .metadata
        .get("sessions", &hash(token))?
        .ok_or_else(ApiError::unauthorized)?;
    if session.expires <= now_ms() {
        return Err(ApiError::unauthorized());
    }
    app.metadata
        .get("users", &session.username)?
        .ok_or_else(ApiError::unauthorized)
}

pub fn admin(app: &App, headers: &HeaderMap) -> ApiResult<User> {
    let u = current(app, headers)?;
    if u.role != "admin" {
        return Err(ApiError::forbidden());
    }
    Ok(u)
}

pub fn editor(app: &App, headers: &HeaderMap) -> ApiResult<User> {
    let u = current(app, headers)?;
    if !matches!(u.role.as_str(), "admin" | "editor") {
        return Err(ApiError::forbidden());
    }
    Ok(u)
}

pub fn agent_cluster(app: &App, headers: &HeaderMap) -> ApiResult<String> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(ApiError::unauthorized)?;
    if let Some(initial) = &app.ingest_token {
        if equal(token, initial) {
            if app
                .metadata
                .get::<bool>("revoked_credentials", &hash(initial))?
                .unwrap_or(false)
            {
                return Err(ApiError::unauthorized());
            }
            return Ok(app.cluster.clone());
        }
    }
    let digest = hash(token);
    for (_, t) in app.metadata.list::<AgentToken>("agent_tokens")? {
        if equal(&digest, &t.token_hash) {
            return Ok(t.cluster_id);
        }
    }
    Err(ApiError::unauthorized())
}

pub fn audit(app: &App, user: &str, action: &str) -> ApiResult<()> {
    let now = now_ms();
    app.metadata.put(
        "audit",
        &format!("{now:020}-{}", uuid::Uuid::new_v4()),
        &json!({"timestamp": now, "user": user, "action": action}),
    )?;
    let entries = app.metadata.list::<serde_json::Value>("audit")?;
    if entries.len() > 2000 {
        for (k, _) in &entries[..entries.len() - 2000] {
            app.metadata.delete("audit", k)?;
        }
    }
    Ok(())
}

fn cookie(app: &App, token: &str, max_age: i64) -> String {
    format!(
        "pertisk_session={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{}",
        if app.secure_cookies { "; Secure" } else { "" }
    )
}

fn create_session(app: &App, user: &User) -> ApiResult<Response> {
    let token = random_token();
    for (k, s) in app.metadata.list::<Session>("sessions")? {
        if s.expires <= now_ms() {
            app.metadata.delete("sessions", &k)?;
        }
    }
    app.metadata.put(
        "sessions",
        &hash(&token),
        &Session {
            username: user.username.clone(),
            expires: now_ms() + SESSION_MS,
        },
    )?;
    let mut response = Json(user.public()).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        cookie(app, &token, SESSION_MS / 1000).parse().unwrap(),
    );
    Ok(response)
}

pub async fn status(State(app): State<App>) -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(
        json!({"setup_required": app.metadata.count("users")? == 0}),
    ))
}

#[derive(Deserialize)]
pub struct Credentials {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub setup_token: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub scope: Scope,
}

fn valid_username(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '@'))
}

async fn make_user(c: Credentials, role: String) -> ApiResult<User> {
    if !valid_username(&c.username) {
        return Err(ApiError::bad(
            "username must contain 1–64 letters, numbers, or _-.@",
        ));
    }
    if !matches!(role.as_str(), "admin" | "editor" | "viewer") {
        return Err(ApiError::bad("invalid role"));
    }
    if role == "admin" && (c.scope.cluster_id.is_some() || c.scope.namespace.is_some()) {
        return Err(ApiError::bad(
            "administrators must have unrestricted access",
        ));
    }
    let password = c.password;
    let password_hash = tokio::task::spawn_blocking(move || password_hash(&password))
        .await
        .map_err(|e| ApiError::internal(e.into()))?
        .map_err(|e| ApiError::bad(&e.to_string()))?;
    Ok(User {
        username: c.username,
        password_hash,
        role,
        scope: c.scope,
    })
}

pub async fn setup(State(app): State<App>, Json(c): Json<Credentials>) -> ApiResult<Response> {
    let _guard = app.auth_lock.lock().await;
    if app.metadata.count("users")? != 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "setup_complete",
            "initial setup is already complete",
        ));
    }
    let mut setup = app.setup_token.lock().await;
    match setup.as_ref() {
        Some(t) if equal(t, &c.setup_token) => {}
        _ => return Err(ApiError::unauthorized()),
    }
    let mut c = c;
    c.scope = Scope::default();
    let user = make_user(c, "admin".into()).await?;
    app.metadata.put("users", &user.username, &user)?;
    *setup = None;
    let _ = std::fs::remove_file(app.data_dir.join("setup-token"));
    audit(&app, &user.username, "setup administrator")?;
    create_session(&app, &user)
}

pub async fn login(State(app): State<App>, Json(c): Json<Credentials>) -> ApiResult<Response> {
    {
        let mut attempts = app.login_attempts.lock().await;
        let now = now_ms();
        attempts.retain(|t| now - *t < 60_000);
        if attempts.len() >= 20 {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "too many sign-in attempts; try again in one minute",
            ));
        }
        attempts.push(now);
    }
    if c.password.len() > 256 {
        return Err(ApiError::unauthorized());
    }
    let user: Option<User> = app.metadata.get("users", &c.username)?;
    let encoded = user
        .as_ref()
        .map(|u| u.password_hash.clone())
        .unwrap_or_else(|| app.dummy_password.clone());
    let username = c.username.clone();
    let valid = tokio::task::spawn_blocking(move || verify_password(&c.password, &encoded))
        .await
        .map_err(|e| ApiError::internal(e.into()))?;
    let _guard = app.auth_lock.lock().await;
    // Recheck the account in case it changed while the password was being verified.
    let user = match user {
        Some(u) => app
            .metadata
            .get::<User>("users", &u.username)?
            .filter(|current| current.password_hash == u.password_hash),
        None => None,
    };
    match user {
        Some(u) if valid => {
            audit(&app, &u.username, "sign in")?;
            create_session(&app, &u)
        }
        _ => {
            let actor: String = username.chars().take(64).collect();
            audit(&app, &actor, "failed sign in")?;
            Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "invalid username or password",
            ))
        }
    }
}

pub async fn logout(State(app): State<App>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(t) = session_token(&headers) {
        let key = hash(t);
        let session: Option<Session> = app.metadata.get("sessions", &key)?;
        app.metadata.delete("sessions", &key)?;
        if let Some(s) = session {
            audit(&app, &s.username, "sign out")?;
        }
    }
    let mut r = Json(json!({"ok": true})).into_response();
    r.headers_mut()
        .insert(header::SET_COOKIE, cookie(&app, "", 0).parse().unwrap());
    Ok(r)
}

pub async fn me(State(app): State<App>, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(current(&app, &headers)?.public()))
}

pub async fn users(
    State(app): State<App>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    admin(&app, &headers)?;
    let users: Vec<_> = app
        .metadata
        .list::<User>("users")?
        .into_iter()
        .map(|(_, u)| u.public())
        .collect();
    Ok(Json(json!(users)))
}

pub async fn create_user(
    State(app): State<App>,
    headers: HeaderMap,
    Json(c): Json<Credentials>,
) -> ApiResult<Json<serde_json::Value>> {
    let a = admin(&app, &headers)?;
    let role = c.role.clone().unwrap_or_else(|| "viewer".into());
    let u = make_user(c, role).await?;
    if !app.metadata.insert_new("users", &u.username, &u)? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "conflict",
            "user already exists",
        ));
    }
    audit(&app, &a.username, &format!("create user {}", u.username))?;
    Ok(Json(u.public()))
}

pub async fn delete_user(
    State(app): State<App>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let a = admin(&app, &headers)?;
    if a.username == username {
        return Err(ApiError::bad("you cannot delete your own account"));
    }
    if !app.metadata.delete("users", &username)? {
        return Err(ApiError::not_found());
    }
    for (k, s) in app.metadata.list::<Session>("sessions")? {
        if s.username == username {
            app.metadata.delete("sessions", &k)?;
        }
    }
    audit(&app, &a.username, &format!("delete user {username}"))?;
    Ok(Json(json!({"ok": true})))
}

pub async fn tokens(
    State(app): State<App>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    admin(&app, &headers)?;
    let items: Vec<_> = app
        .metadata
        .list::<AgentToken>("agent_tokens")?
        .into_iter()
        .map(
            |(_, t)| json!({"id":t.id,"name":t.name,"cluster_id":t.cluster_id,"created":t.created}),
        )
        .collect();
    Ok(Json(json!(items)))
}

#[derive(Deserialize)]
pub struct NewToken {
    name: String,
    cluster_id: String,
}

pub async fn create_token(
    State(app): State<App>,
    headers: HeaderMap,
    Json(c): Json<NewToken>,
) -> ApiResult<Json<serde_json::Value>> {
    let a = admin(&app, &headers)?;
    if c.name.trim().is_empty()
        || c.cluster_id.trim().is_empty()
        || c.name.len() > 100
        || c.cluster_id.len() > 100
    {
        return Err(ApiError::bad("token name and cluster ID are required"));
    }
    let token = random_token();
    let t = AgentToken {
        id: uuid::Uuid::new_v4().to_string(),
        name: c.name,
        cluster_id: c.cluster_id,
        token_hash: hash(&token),
        created: now_ms(),
    };
    app.metadata.put("agent_tokens", &t.id, &t)?;
    audit(
        &app,
        &a.username,
        &format!("create ingestion token {}", t.id),
    )?;
    Ok(Json(
        json!({"id":t.id,"token":token,"cluster_id":t.cluster_id}),
    ))
}

pub async fn delete_token(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let a = admin(&app, &headers)?;
    if !app.metadata.delete("agent_tokens", &id)? {
        return Err(ApiError::not_found());
    }
    audit(&app, &a.username, &format!("revoke ingestion token {id}"))?;
    Ok(Json(json!({"ok":true})))
}

pub fn initial_setup_token(dir: &std::path::Path, configured: Option<String>) -> Result<String> {
    let path = dir.join("setup-token");
    let token = match configured {
        Some(t) => {
            anyhow::ensure!(
                t.len() >= 16,
                "PERTISK_SETUP_TOKEN must contain at least 16 characters"
            );
            t
        }
        None => match std::fs::read_to_string(&path) {
            Ok(t) if t.trim().len() >= 16 => t.trim().to_string(),
            _ => random_token(),
        },
    };
    write_private(&path, token.as_bytes())?;
    Ok(token)
}

#[derive(Deserialize)]
pub struct UpdateUser {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    scope: Option<Scope>,
    #[serde(default)]
    password: Option<String>,
}

fn revoke_sessions(app: &App, username: &str) -> ApiResult<usize> {
    let mut count = 0;
    for (k, s) in app.metadata.list::<Session>("sessions")? {
        if s.username == username && app.metadata.delete("sessions", &k)? {
            count += 1;
        }
    }
    Ok(count)
}

pub async fn update_user(
    State(app): State<App>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(c): Json<UpdateUser>,
) -> ApiResult<Json<serde_json::Value>> {
    let a = admin(&app, &headers)?;
    let _guard = app.auth_lock.lock().await;
    let mut u: User = app
        .metadata
        .get("users", &username)?
        .ok_or_else(ApiError::not_found)?;
    if let Some(role) = c.role {
        if !matches!(role.as_str(), "admin" | "editor" | "viewer") {
            return Err(ApiError::bad("invalid role"));
        }
        u.role = role;
    }
    if let Some(scope) = c.scope {
        u.scope = scope;
    }
    if u.role == "admin" && !u.unrestricted() {
        return Err(ApiError::bad(
            "administrators must have unrestricted access",
        ));
    }
    if a.username == username && u.role != "admin" {
        return Err(ApiError::bad(
            "you cannot remove your own administrator role",
        ));
    }
    if let Some(password) = c.password {
        u.password_hash = tokio::task::spawn_blocking(move || password_hash(&password))
            .await
            .map_err(|e| ApiError::internal(e.into()))?
            .map_err(|e| ApiError::bad(&e.to_string()))?;
    }
    app.metadata.put("users", &username, &u)?;
    if a.username != username {
        revoke_sessions(&app, &username)?;
    }
    audit(
        &app,
        &a.username,
        &format!("update user {username}: role {}", u.role),
    )?;
    Ok(Json(u.public()))
}

pub async fn revoke_user_sessions(
    State(app): State<App>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let a = admin(&app, &headers)?;
    let _guard = app.auth_lock.lock().await;
    if app.metadata.get::<User>("users", &username)?.is_none() {
        return Err(ApiError::not_found());
    }
    let count = revoke_sessions(&app, &username)?;
    audit(
        &app,
        &a.username,
        &format!("revoke sessions for user {username}"),
    )?;
    Ok(Json(json!({"ok":true,"revoked":count})))
}

pub async fn initial_token(
    State(app): State<App>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    admin(&app, &headers)?;
    let revoked = match &app.ingest_token {
        Some(t) => app
            .metadata
            .get::<bool>("revoked_credentials", &hash(t))?
            .unwrap_or(false),
        None => false,
    };
    Ok(Json(json!({
        "configured": app.ingest_token.is_some(),
        "revoked": revoked,
        "cluster_id": app.cluster
    })))
}

pub async fn revoke_initial_token(
    State(app): State<App>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    let a = admin(&app, &headers)?;
    let token = app.ingest_token.as_ref().ok_or_else(ApiError::not_found)?;
    app.metadata
        .put("revoked_credentials", &hash(token), &true)?;
    audit(&app, &a.username, "revoke initial ingestion token")?;
    Ok(Json(json!({"ok":true})))
}
