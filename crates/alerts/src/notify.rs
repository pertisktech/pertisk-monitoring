use crate::AlertState;
use anyhow::{bail, ensure, Context, Result};
use lettre::{transport::smtp::authentication::Credentials, AsyncTransport, Message};
use pertisk_common::{now_ms, Config};
use pertisk_storage::Metadata;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const SECRET_KEYS: &[&str] = &[
    "ALERT_WEBHOOK",
    "ALERT_WEBHOOK_TOKEN",
    "ALERT_SLACK_WEBHOOK",
    "SMTP_USER",
    "SMTP_PASSWORD",
];

pub const CONFIG_KEYS: &[&str] = &[
    "ALERT_WEBHOOK",
    "ALERT_WEBHOOK_FILE",
    "ALERT_WEBHOOK_TOKEN",
    "ALERT_WEBHOOK_TOKEN_FILE",
    "ALERT_SLACK_WEBHOOK",
    "ALERT_SLACK_WEBHOOK_FILE",
    "SMTP_HOST",
    "SMTP_PORT",
    "SMTP_TLS",
    "SMTP_USER",
    "SMTP_USER_FILE",
    "SMTP_PASSWORD",
    "SMTP_PASSWORD_FILE",
    "SMTP_FROM",
    "SMTP_TO",
    "NOTIFICATION_RETRIES",
];

pub fn secret(c: &Config, key: &str) -> Result<Option<String>> {
    let file_key = format!("{key}_FILE");
    match (c.get(key), c.get(&file_key)) {
        (Some(_), Some(_)) => {
            bail!("set only one of PERTISK_{key} and PERTISK_{file_key}")
        }
        (Some(v), None) => Ok(Some(v)),
        (None, Some(path)) => {
            let value = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read PERTISK_{file_key} file"))?;
            let value = value.trim_end_matches(['\r', '\n']).to_string();
            ensure!(!value.is_empty(), "PERTISK_{file_key} file is empty");
            Ok(Some(value))
        }
        (None, None) => Ok(None),
    }
}

struct Email {
    transport: lettre::AsyncSmtpTransport<lettre::Tokio1Executor>,
    from: lettre::message::Mailbox,
    to: Vec<lettre::message::Mailbox>,
}

pub struct Notifier {
    client: reqwest::Client,
    webhook: Option<String>,
    webhook_token: Option<String>,
    slack: Option<String>,
    email: Option<Email>,
    retries: u32,
    retry_delay: Duration,
    pub sent: AtomicU64,
    pub failed: AtomicU64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Delivery {
    pub channel: String,
    pub success: bool,
    pub attempts: u32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub name: String,
    pub configured: bool,
}

fn validate_url(key: &str, value: &str) -> Result<()> {
    let u = url::Url::parse(value)
        .map_err(|_| anyhow::anyhow!("PERTISK_{key} must be an HTTP or HTTPS URL"))?;
    ensure!(
        matches!(u.scheme(), "http" | "https") && u.host_str().is_some(),
        "PERTISK_{key} must be an HTTP or HTTPS URL"
    );
    Ok(())
}

impl Notifier {
    pub fn from_config(c: &Config) -> Result<Self> {
        let webhook = secret(c, "ALERT_WEBHOOK")?;
        let webhook_token = secret(c, "ALERT_WEBHOOK_TOKEN")?;
        let slack = secret(c, "ALERT_SLACK_WEBHOOK")?;
        if let Some(w) = &webhook {
            validate_url("ALERT_WEBHOOK", w)?;
        }
        if let Some(w) = &slack {
            validate_url("ALERT_SLACK_WEBHOOK", w)?;
        }
        ensure!(
            webhook_token.is_none() || webhook.is_some(),
            "PERTISK_ALERT_WEBHOOK_TOKEN requires PERTISK_ALERT_WEBHOOK"
        );
        let user = secret(c, "SMTP_USER")?;
        let password = secret(c, "SMTP_PASSWORD")?;
        let email = if let Some(host) = c.get("SMTP_HOST") {
            let tls = c.or("SMTP_TLS", "starttls");
            let default_port = match tls.as_str() {
                "starttls" => 587,
                "tls" => 465,
                "none" => 25,
                _ => bail!("PERTISK_SMTP_TLS must be starttls, tls, or none"),
            };
            let port = c.number("SMTP_PORT", default_port)?;
            ensure!(port <= 65535, "PERTISK_SMTP_PORT must be between 1 and 65535");
            ensure!(
                user.is_some() == password.is_some(),
                "PERTISK_SMTP_USER and PERTISK_SMTP_PASSWORD must be set together"
            );
            ensure!(
                tls != "none" || user.is_none(),
                "SMTP authentication requires TLS; set PERTISK_SMTP_TLS to starttls or tls"
            );
            type Transport = lettre::AsyncSmtpTransport<lettre::Tokio1Executor>;
            let mut builder = match tls.as_str() {
                "tls" => Transport::relay(&host).context("invalid PERTISK_SMTP_HOST")?,
                "starttls" => {
                    Transport::starttls_relay(&host).context("invalid PERTISK_SMTP_HOST")?
                }
                _ => Transport::builder_dangerous(&host),
            };
            builder = builder
                .port(port as u16)
                .timeout(Some(Duration::from_secs(10)));
            if let (Some(u), Some(p)) = (user, password) {
                builder = builder.credentials(Credentials::new(u, p));
            }
            let from = c
                .require("SMTP_FROM")?
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid PERTISK_SMTP_FROM email address"))?;
            let mut to = Vec::new();
            for address in c.require("SMTP_TO")?.split(',') {
                to.push(
                    address
                        .trim()
                        .parse()
                        .map_err(|_| anyhow::anyhow!("invalid PERTISK_SMTP_TO email address"))?,
                );
            }
            Some(Email {
                transport: builder.build(),
                from,
                to,
            })
        } else {
            for key in [
                "SMTP_PORT",
                "SMTP_TLS",
                "SMTP_USER",
                "SMTP_USER_FILE",
                "SMTP_PASSWORD",
                "SMTP_PASSWORD_FILE",
                "SMTP_FROM",
                "SMTP_TO",
            ] {
                ensure!(
                    c.get(key).is_none(),
                    "PERTISK_{key} requires PERTISK_SMTP_HOST"
                );
            }
            None
        };
        let retries = match c.get("NOTIFICATION_RETRIES") {
            Some(v) => v
                .parse::<u32>()
                .context("PERTISK_NOTIFICATION_RETRIES must be an integer between 0 and 10")?,
            None => 3,
        };
        ensure!(
            retries <= 10,
            "PERTISK_NOTIFICATION_RETRIES must be between 0 and 10"
        );
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            webhook,
            webhook_token,
            slack,
            email,
            retries,
            retry_delay: Duration::from_millis(250),
            sent: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        })
    }

    pub fn webhook_only(webhook: Option<String>) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("HTTP client"),
            webhook,
            webhook_token: None,
            slack: None,
            email: None,
            retries: 3,
            retry_delay: Duration::from_millis(250),
            sent: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        }
    }

    pub fn channels(&self) -> Vec<ChannelInfo> {
        vec![
            ChannelInfo {
                name: "webhook".into(),
                configured: self.webhook.is_some(),
            },
            ChannelInfo {
                name: "slack".into(),
                configured: self.slack.is_some(),
            },
            ChannelInfo {
                name: "email".into(),
                configured: self.email.is_some(),
            },
        ]
    }

    pub fn configured(&self, channel: &str) -> bool {
        self.channels()
            .iter()
            .any(|c| c.name == channel && c.configured)
    }

    async fn once(&self, channel: &str, state: &AlertState) -> std::result::Result<(), (String, bool)> {
        let text = format!("[{}] {}", state.status.to_uppercase(), state.name);
        match channel {
            "webhook" | "slack" => {
                let url = if channel == "webhook" {
                    self.webhook.as_ref()
                } else {
                    self.slack.as_ref()
                }
                .ok_or_else(|| ("notification channel is not configured".to_string(), false))?;
                let mut payload = serde_json::json!({"text": text, "alert": state});
                if channel == "slack" {
                    let value = state
                        .value
                        .map(|v| format!(" (value: {v})"))
                        .unwrap_or_default();
                    payload = serde_json::json!({
                        "text": format!("{text} — severity: {}{value}", state.severity)
                    });
                }
                let mut req = self.client.post(url).json(&payload);
                if channel == "webhook" {
                    if let Some(token) = &self.webhook_token {
                        req = req.bearer_auth(token);
                    }
                }
                match req.send().await {
                    Ok(r) if r.status().is_success() => Ok(()),
                    Ok(r) => {
                        let s = r.status();
                        Err((
                            format!("{channel} returned HTTP {}", s.as_u16()),
                            s.is_server_error() || s.as_u16() == 408 || s.as_u16() == 429,
                        ))
                    }
                    Err(e) => Err((
                        format!("{channel} request failed: {}", e.without_url()),
                        true,
                    )),
                }
            }
            "email" => {
                let email = self
                    .email
                    .as_ref()
                    .ok_or_else(|| ("notification channel is not configured".to_string(), false))?;
                let subject = text.replace(['\r', '\n'], " ");
                let mut builder = Message::builder().from(email.from.clone()).subject(subject);
                for to in &email.to {
                    builder = builder.to(to.clone());
                }
                let body = format!(
                    "{text}\n\nStatus: {}\nSeverity: {}\nValue: {}\nRule: {}\n",
                    state.status,
                    state.severity,
                    state
                        .value
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "none".into()),
                    state.rule_id
                );
                let message = builder
                    .body(body)
                    .map_err(|e| (format!("cannot build email: {e}"), false))?;
                match tokio::time::timeout(
                    Duration::from_secs(15),
                    email.transport.send(message),
                )
                .await
                {
                    Ok(Ok(_)) => Ok(()),
                    Ok(Err(e)) => Err((format!("SMTP delivery failed: {e}"), !e.is_permanent())),
                    Err(_) => Err(("SMTP delivery timed out".into(), true)),
                }
            }
            _ => Err(("unknown notification channel".into(), false)),
        }
    }

    pub async fn send(&self, channel: &str, state: &AlertState) -> Delivery {
        let mut attempts = 0;
        loop {
            attempts += 1;
            match self.once(channel, state).await {
                Ok(()) => {
                    self.sent.fetch_add(1, Ordering::Relaxed);
                    return Delivery {
                        channel: channel.into(),
                        success: true,
                        attempts,
                        error: None,
                    };
                }
                Err((error, retry)) => {
                    if !retry || attempts > self.retries {
                        self.failed.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(channel, "Alert notification failed: {error}");
                        return Delivery {
                            channel: channel.into(),
                            success: false,
                            attempts,
                            error: Some(error),
                        };
                    }
                    let delay = self
                        .retry_delay
                        .saturating_mul(1 << (attempts - 1).min(5));
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }

    pub fn record(
        &self,
        metadata: &Metadata,
        state: &AlertState,
        delivery: &Delivery,
    ) -> Result<()> {
        let now = now_ms();
        metadata.put(
            "notification_history",
            &format!("{now:020}-{}", uuid::Uuid::new_v4()),
            &serde_json::json!({
                "timestamp": now,
                "rule_id": state.rule_id,
                "alert_name": state.name,
                "status": state.status,
                "channel": delivery.channel,
                "success": delivery.success,
                "attempts": delivery.attempts,
                "error": delivery.error,
            }),
        )?;
        let entries = metadata.list::<serde_json::Value>("notification_history")?;
        if entries.len() > 500 {
            for (k, _) in &entries[..entries.len() - 500] {
                metadata.delete("notification_history", k)?;
            }
        }
        Ok(())
    }
}
