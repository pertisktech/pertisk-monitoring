use crate::operations::{self, Volume};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

#[derive(Clone, Serialize, Deserialize)]
struct DiskUsage {
    path: String,
    total_bytes: u64,
    free_bytes: u64,
}

fn token(password: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("pertisk-disk-monitor:{password}").as_bytes())
    )
}

#[derive(Clone)]
struct MonitorState {
    path: PathBuf,
    authorization: Arc<String>,
}

async fn report(
    State(state): State<MonitorState>,
    headers: HeaderMap,
) -> Result<Json<DiskUsage>, StatusCode> {
    let supplied = headers
        .get(header::AUTHORIZATION)
        .map(|v| v.as_bytes())
        .unwrap_or_default();
    if !bool::from(supplied.ct_eq(state.authorization.as_bytes())) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let v = operations::volume(&state.path, 0);
    match (v.total_bytes, v.free_bytes) {
        (Some(total_bytes), Some(free_bytes)) if v.available => Ok(Json(DiskUsage {
            path: v.path,
            total_bytes,
            free_bytes,
        })),
        _ => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

pub async fn serve(path: &str) -> Result<()> {
    let path = PathBuf::from(path);
    ensure!(
        path.is_dir(),
        "disk monitor path must be an existing directory"
    );
    let password = std::env::var("PERTISK_GREPTIME_PASSWORD")
        .context("PERTISK_GREPTIME_PASSWORD is required for the disk monitor")?;
    ensure!(!password.is_empty(), "PERTISK_GREPTIME_PASSWORD is empty");
    let state = MonitorState {
        path,
        authorization: Arc::new(format!("Bearer {}", token(&password))),
    };
    let router = Router::new().route("/disk", get(report)).with_state(state);
    let listener = tokio::net::TcpListener::bind("0.0.0.0:4010").await?;
    tracing::info!("Disk monitor listening on 0.0.0.0:4010");
    tokio::select! {
        result = axum::serve(listener, router) => result?,
        _ = crate::shutdown() => {}
    }
    Ok(())
}

pub struct RemoteDisk {
    client: reqwest::Client,
    url: String,
    token: String,
    minimum: u64,
    cached: Mutex<Option<(Instant, DiskUsage)>>,
}

impl RemoteDisk {
    pub fn new(url: String, password: &str, minimum: u64) -> Result<Arc<Self>> {
        let parsed = reqwest::Url::parse(&url).context("invalid PERTISK_GREPTIME_DISK_URL")?;
        ensure!(
            matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some(),
            "PERTISK_GREPTIME_DISK_URL must be an HTTP or HTTPS URL"
        );
        ensure!(
            parsed.username().is_empty() && parsed.password().is_none(),
            "PERTISK_GREPTIME_DISK_URL must not contain credentials"
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?;
        Ok(Arc::new(Self {
            client,
            url,
            token: token(password),
            minimum,
            cached: Mutex::new(None),
        }))
    }

    async fn refresh(&self) -> Result<()> {
        let usage: DiskUsage = self
            .client
            .get(&self.url)
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            usage.free_bytes <= usage.total_bytes,
            "invalid disk monitor response"
        );
        *self.cached.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), usage));
        Ok(())
    }

    pub async fn start(self: &Arc<Self>) {
        if let Err(e) = self.refresh().await {
            tracing::warn!("Cannot read database disk usage: {e:#}");
        }
        let monitor = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            let mut failed = false;
            loop {
                interval.tick().await;
                match monitor.refresh().await {
                    Ok(()) => {
                        if failed {
                            tracing::info!("Database disk monitor is available again");
                        }
                        failed = false;
                    }
                    Err(e) => {
                        if !failed {
                            tracing::warn!("Cannot read database disk usage: {e:#}");
                        }
                        failed = true;
                    }
                }
            }
        });
    }

    pub fn volume(&self) -> Volume {
        let cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        match cached.as_ref() {
            Some((at, usage)) if at.elapsed() < Duration::from_secs(15) => Volume {
                path: usage.path.clone(),
                available: true,
                total_bytes: Some(usage.total_bytes),
                free_bytes: Some(usage.free_bytes),
                used_bytes: Some(usage.total_bytes - usage.free_bytes),
                low_space: usage.free_bytes < self.minimum,
            },
            _ => Volume {
                path: "/greptimedb_data".into(),
                available: false,
                total_bytes: None,
                free_bytes: None,
                used_bytes: None,
                low_space: false,
            },
        }
    }
}
