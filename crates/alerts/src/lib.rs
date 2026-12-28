pub mod notify;

use anyhow::{ensure, Result};
use pertisk_common::*;
use pertisk_storage::{Metadata, Scope, Signal, TelemetryStore};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertRule {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// metric, logs, or agent
    pub kind: String,
    #[serde(default)]
    pub metric: String,
    #[serde(default = "default_operator")]
    pub operator: String,
    #[serde(default)]
    pub threshold: f64,
    #[serde(default = "default_window")]
    pub window_seconds: u64,
    #[serde(default)]
    pub for_seconds: u64,
    #[serde(default = "default_severity")]
    pub severity: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub silenced_until: Option<i64>,
    /// Notification channels; an empty list sends to every configured channel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Silence {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub starts_at: i64,
    pub ends_at: i64,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub created_by: String,
    #[serde(default)]
    pub created_at: i64,
}

impl Silence {
    pub fn matches(&self, rule: &AlertRule, now: i64) -> bool {
        self.starts_at <= now
            && now < self.ends_at
            && self.rule_id.as_ref().map(|v| v == &rule.id).unwrap_or(true)
            && self
                .namespace
                .as_ref()
                .map(|v| rule.namespace.as_ref() == Some(v))
                .unwrap_or(true)
            && self
                .severity
                .as_ref()
                .map(|v| v == &rule.severity)
                .unwrap_or(true)
    }
}

fn default_operator() -> String {
    ">".into()
}
fn default_window() -> u64 {
    300
}
fn default_severity() -> String {
    "warning".into()
}
fn default_enabled() -> bool {
    true
}

impl AlertRule {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty() && self.name.len() <= 200,
            "alert name is required"
        );
        ensure!(
            matches!(self.kind.as_str(), "metric" | "logs" | "agent"),
            "alert kind must be metric, logs, or agent"
        );
        ensure!(
            matches!(self.operator.as_str(), ">" | ">=" | "<" | "<="),
            "invalid alert operator"
        );
        ensure!(self.threshold.is_finite(), "invalid threshold");
        ensure!(
            (10..=86400).contains(&self.window_seconds),
            "alert window must be between 10 and 86400 seconds"
        );
        ensure!(self.for_seconds <= 86400, "alert duration is too long");
        if self.kind == "metric" {
            ensure!(!self.metric.is_empty(), "metric name is required");
        }
        ensure!(
            self.channels
                .iter()
                .all(|c| matches!(c.as_str(), "webhook" | "slack" | "email")),
            "notification channels must be webhook, slack, or email"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AlertState {
    pub rule_id: String,
    pub name: String,
    pub status: String,
    pub severity: String,
    pub value: Option<f64>,
    pub since: i64,
    pub updated: i64,
    #[serde(default)]
    pub notified: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Heartbeat {
    pub cluster_id: String,
    pub node: String,
    pub version: String,
    pub timestamp: i64,
    #[serde(default)]
    pub dropped: u64,
    #[serde(default)]
    pub queued: u64,
}

fn compare(value: f64, op: &str, threshold: f64) -> bool {
    match op {
        ">" => value > threshold,
        ">=" => value >= threshold,
        "<" => value < threshold,
        "<=" => value <= threshold,
        _ => false,
    }
}

pub fn transition(
    rule: &AlertRule,
    previous: Option<&AlertState>,
    value: Option<f64>,
    now: i64,
) -> AlertState {
    let triggered = value
        .map(|v| compare(v, &rule.operator, rule.threshold))
        .unwrap_or(false);
    let prev_status = previous.map(|p| p.status.as_str()).unwrap_or("ok");
    let mut state = AlertState {
        rule_id: rule.id.clone(),
        name: rule.name.clone(),
        status: "ok".into(),
        severity: rule.severity.clone(),
        value,
        since: now,
        updated: now,
        notified: false,
    };
    if triggered {
        let active = matches!(prev_status, "pending" | "firing");
        if active {
            state.since = previous.unwrap().since;
            state.notified = previous.unwrap().notified;
        }
        state.status = if now - state.since >= rule.for_seconds as i64 * 1000 {
            "firing"
        } else {
            "pending"
        }
        .into();
    } else if prev_status == "firing" {
        state.status = "resolved".into();
        state.notified = previous.unwrap().notified;
    } else if prev_status == "resolved" {
        state.since = previous.unwrap().since;
        state.status = "resolved".into();
        state.notified = previous.unwrap().notified;
    }
    state
}

pub async fn evaluate(
    rule: &AlertRule,
    metadata: &Metadata,
    storage: &dyn TelemetryStore,
) -> Result<Option<f64>> {
    let now = now_ms();
    let q = Query {
        from: Some(now - rule.window_seconds as i64 * 1000),
        to: Some(now + 1000),
        namespace: rule.namespace.clone(),
        name: if rule.kind == "metric" {
            Some(rule.metric.clone())
        } else {
            None
        },
        severity: if rule.kind == "logs" {
            Some("error".into())
        } else {
            None
        },
        limit: Some(20000),
        ..Default::default()
    };
    match rule.kind.as_str() {
        "metric" => {
            if let Some(db) = storage.greptime() {
                return db.scalar(Signal::Metrics, &q, &Scope::default()).await;
            }
            let page = storage
                .query(Signal::Metrics, &q, &Scope::default())
                .await?;
            let values: Vec<f64> = page
                .items
                .iter()
                .filter_map(|v| v.get("value").and_then(|v| v.as_f64()))
                .collect();
            if values.is_empty() {
                Ok(None)
            } else {
                Ok(Some(values.iter().sum::<f64>() / values.len() as f64))
            }
        }
        "logs" => {
            if let Some(db) = storage.greptime() {
                return Ok(Some(
                    db.scalar(Signal::Logs, &q, &Scope::default())
                        .await?
                        .unwrap_or(0.0),
                ));
            }
            let page = storage.query(Signal::Logs, &q, &Scope::default()).await?;
            Ok(Some(page.items.len() as f64))
        }
        "agent" => {
            let agents = metadata.list::<Heartbeat>("agents")?;
            let stale = agents
                .iter()
                .filter(|(_, a)| now - a.timestamp > rule.window_seconds as i64 * 1000)
                .count();
            Ok(Some(stale as f64))
        }
        _ => Ok(None),
    }
}

pub async fn run(
    metadata: Arc<Metadata>,
    storage: Arc<dyn TelemetryStore>,
    webhook: Option<String>,
) {
    run_with_notifier(
        metadata,
        storage,
        Arc::new(notify::Notifier::webhook_only(webhook)),
    )
    .await
}

pub async fn run_with_notifier(
    metadata: Arc<Metadata>,
    storage: Arc<dyn TelemetryStore>,
    notifier: Arc<notify::Notifier>,
) {
    loop {
        let result = metadata
            .gate
            .scope(tick(&metadata, storage.as_ref(), &notifier))
            .await;
        if let Err(e) = result {
            tracing::warn!("Alert evaluation failed: {e:#}");
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

async fn tick(
    metadata: &Metadata,
    storage: &dyn TelemetryStore,
    notifier: &notify::Notifier,
) -> Result<()> {
    let silences = metadata.list::<Silence>("silences")?;
    for (id, rule) in metadata.list::<AlertRule>("alert_rules")? {
        if !rule.enabled {
            metadata.delete("alert_states", &id)?;
            metadata.delete("alert_notifications", &id)?;
            continue;
        }
        let value = match evaluate(&rule, metadata, storage).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("Cannot evaluate alert {}: {e:#}", rule.name);
                continue;
            }
        };
        let previous = metadata.get::<AlertState>("alert_states", &id)?;
        let now = now_ms();
        let mut state = transition(&rule, previous.as_ref(), value, now);
        if previous.as_ref().map(|p| p.status.as_str()) != Some(state.status.as_str())
            && matches!(state.status.as_str(), "firing" | "resolved")
        {
            metadata.put("alert_history", &format!("{now:020}-{id}"), &state)?;
            let history = metadata.list::<AlertState>("alert_history")?;
            if history.len() > 1000 {
                for (key, _) in &history[..history.len() - 1000] {
                    metadata.delete("alert_history", key)?;
                }
            }
        }
        let silenced = rule.silenced_until.map(|t| t > now).unwrap_or(false)
            || silences.iter().any(|(_, s)| s.matches(&rule, now));

        let channels: Vec<String> = notifier
            .channels()
            .into_iter()
            .filter(|c| c.configured)
            .map(|c| c.name)
            .filter(|c| rule.channels.is_empty() || rule.channels.contains(c))
            .collect();

        let mut delivered: BTreeMap<String, bool> =
            match metadata.get("alert_notifications", &id)? {
                Some(v) => v,
                None => {
                    let legacy = previous.as_ref().map(|p| p.notified).unwrap_or(false);
                    channels.iter().map(|c| (c.clone(), legacy)).collect()
                }
            };
        let prev_status = previous.as_ref().map(|p| p.status.as_str()).unwrap_or("ok");
        if matches!(state.status.as_str(), "pending" | "firing")
            && !matches!(prev_status, "pending" | "firing")
        {
            delivered.clear();
        }

        for channel in &channels {
            let notified = delivered.get(channel).copied().unwrap_or(false);
            let should_send = !silenced
                && ((state.status == "firing" && !notified)
                    || (state.status == "resolved" && notified));
            if should_send {
                let delivery = notifier.send(channel, &state).await;
                if delivery.success {
                    delivered.insert(channel.clone(), state.status == "firing");
                    metadata.put("alert_notifications", &id, &delivered)?;
                }
                notifier.record(metadata, &state, &delivery)?;
            }
        }
        if !channels.is_empty() {
            state.notified = channels
                .iter()
                .any(|c| delivered.get(c).copied().unwrap_or(false));
        }
        // Avoid recreating state if the rule was deleted during evaluation.
        if metadata.get::<AlertRule>("alert_rules", &id)?.is_some() {
            metadata.put("alert_states", &id, &state)?;
            metadata.put("alert_notifications", &id, &delivered)?;
        } else {
            metadata.delete("alert_notifications", &id)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_lifecycle() {
        let rule: AlertRule = serde_json::from_value(serde_json::json!({
            "id":"a", "name":"High CPU", "kind":"metric", "metric":"cpu",
            "threshold":80, "for_seconds":10
        }))
        .unwrap();
        let a = transition(&rule, None, Some(90.0), 0);
        assert_eq!(a.status, "pending");
        let b = transition(&rule, Some(&a), Some(90.0), 10000);
        assert_eq!(b.status, "firing");
        let c = transition(&rule, Some(&b), Some(10.0), 20000);
        assert_eq!(c.status, "resolved");
    }
}

#[cfg(test)]
mod notification_tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct EmptyStore;
    impl TelemetryStore for EmptyStore {
        fn write<'a>(&'a self, _: &'a Batch) -> pertisk_storage::StorageFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn query<'a>(
            &'a self,
            _: Signal,
            _: &'a Query,
            _: &'a Scope,
        ) -> pertisk_storage::StorageFuture<'a, pertisk_storage::Page<serde_json::Value>> {
            Box::pin(async {
                Ok(pertisk_storage::Page {
                    items: vec![],
                    next_cursor: None,
                })
            })
        }
        fn metric_names<'a>(
            &'a self,
            _: &'a Query,
            _: &'a Scope,
        ) -> pertisk_storage::StorageFuture<'a, Vec<String>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn health(&self) -> pertisk_storage::StorageFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    async fn http_server() -> (
        String,
        Arc<Mutex<Vec<serde_json::Value>>>,
        Arc<Mutex<usize>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let failures = Arc::new(Mutex::new(0usize));
        let r = received.clone();
        let f = failures.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let r = r.clone();
                let f = f.clone();
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        let n = socket.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&buf[..n]);
                        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&data[..pos]).to_lowercase();
                            let len: usize = headers
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse().ok())
                                .unwrap_or(0);
                            if data.len() >= pos + 4 + len {
                                let fail = {
                                    let mut f = f.lock().unwrap();
                                    if *f > 0 {
                                        *f -= 1;
                                        true
                                    } else {
                                        false
                                    }
                                };
                                if !fail {
                                    r.lock().unwrap().push(
                                        serde_json::from_slice(&data[pos + 4..pos + 4 + len])
                                            .unwrap(),
                                    );
                                }
                                let status = if fail {
                                    "503 Service Unavailable"
                                } else {
                                    "200 OK"
                                };
                                let response = format!(
                                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                );
                                let _ = socket.write_all(response.as_bytes()).await;
                                return;
                            }
                        }
                    }
                });
            }
        });
        (format!("http://{addr}/notify"), received, failures)
    }

    async fn smtp_server() -> (u16, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let messages = Arc::new(Mutex::new(Vec::new()));
        let m = messages.clone();
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let m = m.clone();
                tokio::spawn(async move {
                    let (read, mut write) = socket.into_split();
                    let mut lines = BufReader::new(read).lines();
                    write.write_all(b"220 localhost ESMTP\r\n").await.unwrap();
                    let mut data = false;
                    let mut message = String::new();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if data {
                            if line == "." {
                                data = false;
                                m.lock().unwrap().push(std::mem::take(&mut message));
                                write.write_all(b"250 OK\r\n").await.unwrap();
                            } else {
                                message.push_str(&line);
                                message.push('\n');
                            }
                            continue;
                        }
                        let upper = line.to_uppercase();
                        if upper.starts_with("DATA") {
                            data = true;
                            write
                                .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                                .await
                                .unwrap();
                        } else if upper.starts_with("QUIT") {
                            let _ = write.write_all(b"221 Bye\r\n").await;
                            break;
                        } else {
                            write.write_all(b"250 OK\r\n").await.unwrap();
                        }
                    }
                });
            }
        });
        (port, messages)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notifications_respect_silences_and_survive_restarts() {
        let (webhook, webhooks, failures) = http_server().await;
        let (slack, slacks, _) = http_server().await;
        let (smtp_port, emails) = smtp_server().await;
        let dir = std::env::temp_dir().join(format!("pertisk-alerts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let secret_file = dir.join("slack");
        std::fs::write(&secret_file, &slack).unwrap();
        let config = Config::from_pairs([
            ("ALERT_WEBHOOK", webhook.as_str()),
            ("ALERT_SLACK_WEBHOOK_FILE", secret_file.to_str().unwrap()),
            ("SMTP_HOST", "127.0.0.1"),
            ("SMTP_PORT", &smtp_port.to_string()),
            ("SMTP_TLS", "none"),
            ("SMTP_FROM", "alerts@example.com"),
            ("SMTP_TO", "ops@example.com"),
        ]);
        let notifier = notify::Notifier::from_config(&config).unwrap();
        let path = dir.join("metadata.redb");
        let metadata = Metadata::open(&path).unwrap();
        let rule: AlertRule = serde_json::from_value(json!({
            "id":"a","name":"Missing agent","kind":"agent","threshold":0
        }))
        .unwrap();
        metadata.put("alert_rules", "a", &rule).unwrap();
        metadata
            .put(
                "agents",
                "n",
                &Heartbeat {
                    node: "n".into(),
                    timestamp: 0,
                    ..Default::default()
                },
            )
            .unwrap();
        metadata
            .put(
                "silences",
                "s",
                &Silence {
                    id: "s".into(),
                    rule_id: Some("a".into()),
                    starts_at: now_ms() - 1000,
                    ends_at: now_ms() + 60_000,
                    ..Default::default()
                },
            )
            .unwrap();

        metadata
            .gate
            .scope(tick(&metadata, &EmptyStore, &notifier))
            .await
            .unwrap();
        assert!(webhooks.lock().unwrap().is_empty());

        metadata.delete("silences", "s").unwrap();
        *failures.lock().unwrap() = 1;
        metadata
            .gate
            .scope(tick(&metadata, &EmptyStore, &notifier))
            .await
            .unwrap();
        assert_eq!(webhooks.lock().unwrap().len(), 1);
        assert_eq!(slacks.lock().unwrap().len(), 1);
        assert_eq!(emails.lock().unwrap().len(), 1);
        assert_eq!(webhooks.lock().unwrap()[0]["alert"]["status"], "firing");

        drop(metadata);
        let metadata = Metadata::open(&path).unwrap();
        metadata
            .gate
            .scope(tick(&metadata, &EmptyStore, &notifier))
            .await
            .unwrap();
        assert_eq!(webhooks.lock().unwrap().len(), 1);

        metadata
            .put(
                "agents",
                "n",
                &Heartbeat {
                    node: "n".into(),
                    timestamp: now_ms(),
                    ..Default::default()
                },
            )
            .unwrap();
        // Slack continues to receive the resolution even if webhook delivery fails completely.
        *failures.lock().unwrap() = 100;
        metadata
            .gate
            .scope(tick(&metadata, &EmptyStore, &notifier))
            .await
            .unwrap();
        assert_eq!(slacks.lock().unwrap().len(), 2);
        *failures.lock().unwrap() = 0;
        metadata
            .gate
            .scope(tick(&metadata, &EmptyStore, &notifier))
            .await
            .unwrap();
        assert_eq!(webhooks.lock().unwrap().len(), 2);
        assert_eq!(webhooks.lock().unwrap()[1]["alert"]["status"], "resolved");
        assert_eq!(slacks.lock().unwrap().len(), 2);
        assert_eq!(emails.lock().unwrap().len(), 2);

        drop(metadata);
        std::fs::remove_dir_all(dir).unwrap();
    }

    use serde_json::json;
}
