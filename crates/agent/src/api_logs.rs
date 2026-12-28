use crate::logs::{self, Options};
use anyhow::{ensure, Context, Result};
use pertisk_common::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ApiCheckpoint {
    #[serde(default)]
    pub container_id: String,
    #[serde(default)]
    pub restart_count: i64,
    /// Last consumed timestamp in nanoseconds since the Unix epoch.
    #[serde(default)]
    pub timestamp: Option<i64>,
    /// Number of consumed lines sharing the last timestamp.
    #[serde(default)]
    pub count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceMode {
    File,
    Api,
    Auto,
}

impl SourceMode {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "file" => Ok(Self::File),
            "api" => Ok(Self::Api),
            "auto" => Ok(Self::Auto),
            _ => anyhow::bail!("PERTISK_LOG_SOURCE must be file, api, or auto"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Container {
    pub key: String,
    pub resource: Resource,
    pub container_id: String,
    pub restart_count: i64,
}

pub fn containers(pods: &[Value], node: &str, cluster: &str) -> Vec<Container> {
    let mut out = Vec::new();
    for p in pods {
        let base = crate::pod_resource(p, node, cluster);
        if base.pod.is_empty() || base.namespace.is_empty() {
            continue;
        }
        let mut statuses = BTreeMap::new();
        for field in [
            "initContainerStatuses",
            "containerStatuses",
            "ephemeralContainerStatuses",
        ] {
            if let Some(items) = p["status"][field].as_array() {
                for s in items {
                    if let Some(name) = s["name"].as_str() {
                        statuses.insert(name.to_string(), s);
                    }
                }
            }
        }
        for field in ["initContainers", "containers", "ephemeralContainers"] {
            if let Some(items) = p["spec"][field].as_array() {
                for c in items {
                    let Some(name) = c["name"].as_str() else {
                        continue;
                    };
                    let Some(status) = statuses.get(name) else {
                        continue;
                    };
                    let started = status["state"].get("running").is_some()
                        || status["state"].get("terminated").is_some()
                        || status["lastState"].get("terminated").is_some();
                    if !started {
                        continue;
                    }
                    let mut resource = base.clone();
                    resource.container = name.to_string();
                    let id = if base.pod_uid.is_empty() {
                        format!("{}/{}", base.namespace, base.pod)
                    } else {
                        base.pod_uid.clone()
                    };
                    out.push(Container {
                        key: format!("{id}/{name}"),
                        resource,
                        container_id: status["containerID"].as_str().unwrap_or("").to_string(),
                        restart_count: status["restartCount"].as_i64().unwrap_or(0),
                    });
                }
            }
        }
    }
    out
}

pub fn file_available(groups: &[logs::Group], c: &Container, node: &str, cluster: &str) -> bool {
    groups.iter().any(|g| {
        let r = logs::resource_for(&g.path, node, cluster);
        let same_pod = if !c.resource.pod_uid.is_empty() && !r.pod_uid.is_empty() {
            r.pod_uid == c.resource.pod_uid
        } else {
            r.namespace == c.resource.namespace && r.pod == c.resource.pod
        };
        same_pod
            && r.container == c.resource.container
            && g.path.is_file()
            && std::fs::File::open(&g.path).is_ok()
    })
}

#[derive(Default)]
pub struct Decoder {
    pub checkpoint: ApiCheckpoint,
    pending: Vec<u8>,
    entries: Vec<Entry>,
    same_count: u64,
    pub done: bool,
}

struct Entry {
    text: String,
    timestamp: i64,
    nanos: i64,
    occurrence: u64,
}

impl Decoder {
    pub fn new(checkpoint: ApiCheckpoint) -> Self {
        Self {
            checkpoint,
            ..Default::default()
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<()> {
        self.pending.extend_from_slice(data);
        let mut start = 0;
        while let Some(end) = self.pending[start..].iter().position(|b| *b == b'\n') {
            let line = self.pending[start..start + end].to_vec();
            start += end + 1;
            self.line(&line);
            if self.done {
                break;
            }
        }
        self.pending.drain(..start);
        if !self.done && self.pending.len() >= 256 * 1024 {
            let line = std::mem::take(&mut self.pending);
            self.line(&line);
        }
        Ok(())
    }

    fn line(&mut self, line: &[u8]) {
        let text = String::from_utf8_lossy(line);
        let text = text.trim_end_matches('\r');
        let (nanos, content) = match text.split_once(' ') {
            Some((ts, rest)) => match parse_nanos(ts) {
                Some(n) => (n, rest),
                None => (self.fallback(), text),
            },
            None => match parse_nanos(text) {
                Some(n) => (n, ""),
                None => (self.fallback(), text),
            },
        };

        let occurrence = match self.checkpoint.timestamp {
            Some(last) if nanos < last => return,
            Some(last) if nanos == last => {
                self.same_count += 1;
                if self.same_count <= self.checkpoint.count {
                    return;
                }
                self.same_count
            }
            _ => {
                self.same_count = 1;
                1
            }
        };
        self.checkpoint.timestamp = Some(nanos);
        self.checkpoint.count = occurrence;
        self.entries.push(Entry {
            text: content.to_string(),
            timestamp: nanos / 1_000_000,
            nanos,
            occurrence,
        });
        if self.entries.len() >= 200 {
            self.done = true;
        }
    }

    fn fallback(&self) -> i64 {
        self.entries
            .last()
            .map(|e| e.nanos)
            .or(self.checkpoint.timestamp)
            .unwrap_or_else(|| now_ms() * 1_000_000)
    }

    pub fn finish(
        mut self,
        c: &Container,
        options: &Options,
        eof: bool,
    ) -> (Vec<LogRecord>, ApiCheckpoint) {
        if eof && !self.done && !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.line(&line);
        }
        let mut records: Vec<LogRecord> = Vec::new();
        let mut raw_previous: Option<String> = None;
        for e in self.entries {
            if let (Some(last), Some(prev)) = (records.last_mut(), raw_previous.as_mut()) {
                if options.multiline.enabled()
                    && prev.len() + e.text.len() < 256 * 1024
                    && options.multiline.continues(prev, &e.text)
                {
                    prev.push('\n');
                    prev.push_str(&e.text);
                    let id = last.record_id.clone();
                    let ts = last.timestamp;
                    *last = logs::parse_with(
                        &options.redactor,
                        prev,
                        ts,
                        "stdout",
                        c.resource.clone(),
                        id,
                    );
                    continue;
                }
            }
            let id = hash(format!(
                "api:{}:{}:{}:{}:{}",
                c.key, self.checkpoint.container_id, e.nanos, e.occurrence, e.text
            ));
            records.push(logs::parse_with(
                &options.redactor,
                &e.text,
                e.timestamp,
                "stdout",
                c.resource.clone(),
                id,
            ));
            raw_previous = Some(e.text);
        }
        (records, self.checkpoint)
    }
}

fn parse_nanos(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()?
        .timestamp_nanos_opt()
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub async fn fetch(
    discovery: &crate::Discovery,
    c: &Container,
    checkpoint: ApiCheckpoint,
    previous: bool,
    options: &Options,
) -> Result<(Vec<LogRecord>, ApiCheckpoint)> {
    ensure!(
        valid_segment(&c.resource.namespace) && valid_segment(&c.resource.pod),
        "invalid Kubernetes pod name"
    );
    let mut query = vec![
        ("container", c.resource.container.clone()),
        ("timestamps", "true".to_string()),
        ("follow", "false".to_string()),
    ];
    if previous {
        query.push(("previous", "true".to_string()));
    }
    if let Some(ts) = checkpoint.timestamp {
        if let Some(t) = chrono::DateTime::from_timestamp(ts.div_euclid(1_000_000_000), 0) {
            query.push((
                "sinceTime",
                t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            ));
        }
    }
    let url = format!(
        "{}/api/v1/namespaces/{}/pods/{}/log",
        discovery.base,
        encode(&c.resource.namespace),
        encode(&c.resource.pod)
    );
    let token = std::fs::read_to_string(&discovery.token_path)?;
    let mut response = discovery
        .client
        .get(url)
        .query(&query)
        .bearer_auth(token.trim())
        .send()
        .await?
        .error_for_status()?;

    let mut decoder = Decoder::new(checkpoint);
    let mut scanned = 0usize;
    let mut eof = false;
    loop {
        let chunk = response
            .chunk()
            .await
            .context("cannot read Kubernetes logs")?;
        let Some(chunk) = chunk else {
            eof = true;
            break;
        };
        scanned += chunk.len();
        decoder.feed(&chunk)?;
        if decoder.done {
            break;
        }
        if scanned >= 16 * 1024 * 1024 {
            anyhow::bail!("Kubernetes log response exceeds 16 MiB scan limit");
        }
    }
    Ok(decoder.finish(c, options, eof))
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container() -> Container {
        Container {
            key: "uid/app".into(),
            resource: Resource::default(),
            container_id: "c1".into(),
            restart_count: 0,
        }
    }

    #[test]
    fn deduplicates_overlapping_api_responses() {
        let c = container();
        let o = Options::default();
        let mut d = Decoder::new(ApiCheckpoint::default());
        d.feed(b"2026-12-28T00:00:00.1Z first\n2026-12-28T00:00:00.1Z sec")
            .unwrap();
        d.feed(b"ond\n").unwrap();
        let (logs, cp) = d.finish(&c, &o, true);
        assert_eq!(logs.len(), 2);

        let mut d = Decoder::new(cp);
        d.feed(
            b"2026-12-28T00:00:00.1Z first\n2026-12-28T00:00:00.1Z second\n2026-12-28T00:00:01Z password=abc\n",
        )
        .unwrap();
        let (logs, _) = d.finish(&c, &o, true);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].message, "password=[REDACTED]");
    }

    #[tokio::test]
    async fn fetches_kubernetes_api_logs_with_timestamp_cursor() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                requests.push(String::from_utf8_lossy(&buf[..n]).to_string());
                let body = "2026-12-28T00:00:00Z hello\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        let token = std::env::temp_dir().join(format!("pertisk-token-{}", uuid::Uuid::new_v4()));
        std::fs::write(&token, "test-token").unwrap();
        let d = crate::Discovery {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base: format!("http://{addr}"),
            token_path: token.to_string_lossy().into(),
        };
        let mut c = container();
        c.resource.namespace = "default".into();
        c.resource.pod = "web".into();
        c.resource.container = "app".into();
        let (logs, cp) = fetch(&d, &c, ApiCheckpoint::default(), false, &Options::default())
            .await
            .unwrap();
        assert_eq!(logs.len(), 1);
        let (logs, _) = fetch(&d, &c, cp, false, &Options::default()).await.unwrap();
        assert!(logs.is_empty());
        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("GET /api/v1/namespaces/default/pods/web/log?"));
        assert!(requests[0].contains("timestamps=true"));
        assert!(requests[1].contains("sinceTime="));
        assert!(requests[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer test-token"));
        std::fs::remove_file(token).unwrap();
    }
}
