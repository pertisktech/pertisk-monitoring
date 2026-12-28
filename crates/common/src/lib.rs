pub mod transport;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

pub const VERSION: &str = env!("PERTISK_VERSION");
pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_BODY: usize = 4 * 1024 * 1024;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data.as_ref()))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Resource {
    pub cluster_id: String,
    pub node: String,
    pub namespace: String,
    pub workload_kind: String,
    pub workload_name: String,
    pub pod: String,
    pub pod_uid: String,
    pub container: String,
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LogRecord {
    pub timestamp: i64,
    pub record_id: String,
    #[serde(default)]
    pub observed_timestamp: i64,
    #[serde(default)]
    pub resource: Resource,
    pub severity: String,
    #[serde(default)]
    pub stream: String,
    pub message: String,
    #[serde(default)]
    pub attributes: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub trace_id: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MetricType {
    #[default]
    Gauge,
    Counter,
    Histogram,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MetricRecord {
    pub timestamp: i64,
    pub record_id: String,
    #[serde(default)]
    pub resource: Resource,
    pub name: String,
    #[serde(default)]
    pub metric_type: MetricType,
    pub value: f64,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EventRecord {
    pub timestamp: i64,
    pub record_id: String,
    #[serde(default)]
    pub resource: Resource,
    pub event_type: String,
    pub reason: String,
    pub message: String,
    #[serde(default)]
    pub count: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ResourceRecord {
    pub kind: String,
    pub uid: String,
    pub name: String,
    pub resource: Resource,
    pub status: String,
    #[serde(default)]
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Batch {
    pub schema_version: u32,
    pub batch_id: String,
    #[serde(default)]
    pub logs: Vec<LogRecord>,
    #[serde(default)]
    pub metrics: Vec<MetricRecord>,
    #[serde(default)]
    pub events: Vec<EventRecord>,
}

impl Default for Batch {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            batch_id: uuid::Uuid::new_v4().to_string(),
            logs: vec![],
            metrics: vec![],
            events: vec![],
        }
    }
}

impl Batch {
    pub fn len(&self) -> usize {
        self.logs.len() + self.metrics.len() + self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn validate_and_bind(&mut self, cluster: &str) -> Result<()> {
        ensure!(
            self.schema_version == SCHEMA_VERSION,
            "unsupported schema version: {}",
            self.schema_version
        );
        ensure!(
            !self.batch_id.is_empty() && self.batch_id.len() <= 128,
            "invalid batch_id"
        );
        ensure!(self.len() <= 5000, "batch exceeds 5000 records");
        let now = now_ms();
        let check = |ts: i64, id: &str, r: &mut Resource| -> Result<()> {
            ensure!(!id.is_empty() && id.len() <= 256, "invalid record_id");
            ensure!(ts > 0 && ts <= now + 24 * 3600 * 1000, "invalid timestamp");
            ensure!(
                r.cluster_id.is_empty() || r.cluster_id == cluster,
                "cluster_id does not match ingestion credential"
            );
            r.cluster_id = cluster.to_string();
            Ok(())
        };
        for l in &mut self.logs {
            check(l.timestamp, &l.record_id, &mut l.resource)?;
            l.severity = normalize_severity(&l.severity);
            if l.observed_timestamp == 0 {
                l.observed_timestamp = now;
            }
        }
        for m in &mut self.metrics {
            check(m.timestamp, &m.record_id, &mut m.resource)?;
            ensure!(
                !m.name.is_empty() && m.name.len() <= 256,
                "invalid metric name"
            );
            ensure!(m.value.is_finite(), "metric value must be finite");
        }
        for e in &mut self.events {
            check(e.timestamp, &e.record_id, &mut e.resource)?;
        }
        Ok(())
    }
}

pub fn normalize_severity(s: &str) -> String {
    match s.to_ascii_lowercase().as_str() {
        "trace" => "trace",
        "debug" => "debug",
        "warn" | "warning" => "warn",
        "error" | "err" => "error",
        "fatal" | "critical" | "panic" => "fatal",
        _ => "info",
    }
    .to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub cluster_id: Option<String>,
    pub namespace: Option<String>,
    pub node: Option<String>,
    pub pod: Option<String>,
    pub severity: Option<String>,
    pub search: Option<String>,
    pub name: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<Cursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Cursor {
    pub timestamp: i64,
    pub record_id: String,
}

pub type ConfigCommand = (String, Option<String>);

/// Configuration from an optional JSON file, overridden by PERTISK_* environment variables.
#[derive(Debug, Clone, Default)]
pub struct Config {
    values: HashMap<String, String>,
}

impl Config {
    pub fn load() -> Result<Self> {
        Self::load_inner(false).map(|(c, _)| c)
    }

    /// Load configuration together with an optional server maintenance command.
    pub fn load_with_command() -> Result<(Self, Option<ConfigCommand>)> {
        Self::load_inner(true)
    }

    fn load_inner(commands: bool) -> Result<(Self, Option<ConfigCommand>)> {
        let mut values = HashMap::new();
        let mut args = std::env::args().skip(1);
        let mut file = std::env::var("PERTISK_CONFIG").ok();
        let mut command = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--config" => file = Some(args.next().context("--config requires a file path")?),
                "--generate-openapi" | "restore" | "verify-backup" if commands => {
                    ensure!(command.is_none(), "only one command can be specified");
                    let value = if arg == "--generate-openapi" {
                        None
                    } else {
                        Some(
                            args.next()
                                .with_context(|| format!("{arg} requires a backup directory"))?,
                        )
                    };
                    command = Some((arg, value));
                }
                _ => bail!("unknown argument: {arg}"),
            }
        }
        if let Some(file) = file {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("cannot read configuration file {file}"))?;
            let obj: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(&text).context("configuration must be a JSON object")?;
            for (k, v) in obj {
                let value = match v {
                    serde_json::Value::String(s) => s,
                    serde_json::Value::Number(_) | serde_json::Value::Bool(_) => v.to_string(),
                    _ => bail!("configuration value {k} must be a string, number, or boolean"),
                };
                values.insert(k.to_ascii_uppercase(), value);
            }
        }
        for (k, v) in std::env::vars() {
            if let Some(k) = k.strip_prefix("PERTISK_") {
                if k != "CONFIG" {
                    values.insert(k.to_string(), v);
                }
            }
        }
        Ok((Self { values }, command))
    }

    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        Self {
            values: pairs
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.values.get(key).filter(|v| !v.is_empty()).cloned()
    }

    pub fn or(&self, key: &str, default: &str) -> String {
        self.get(key).unwrap_or_else(|| default.to_string())
    }

    pub fn require(&self, key: &str) -> Result<String> {
        self.get(key)
            .with_context(|| format!("missing required configuration PERTISK_{key}"))
    }

    pub fn number(&self, key: &str, default: u64) -> Result<u64> {
        match self.get(key) {
            Some(v) => {
                let n: u64 = v
                    .parse()
                    .with_context(|| format!("PERTISK_{key} must be a positive integer"))?;
                ensure!(n > 0, "PERTISK_{key} must be greater than zero");
                Ok(n)
            }
            None => Ok(default),
        }
    }

    pub fn flag(&self, key: &str) -> Result<bool> {
        match self.get(key).as_deref() {
            None | Some("false") | Some("0") => Ok(false),
            Some("true") | Some("1") => Ok(true),
            Some(_) => bail!("PERTISK_{key} must be true or false"),
        }
    }

    pub fn validate_keys(&self, allowed: &[&str]) -> Result<()> {
        for k in self.values.keys() {
            ensure!(
                allowed.contains(&k.as_str()),
                "unknown configuration PERTISK_{k}"
            );
        }
        Ok(())
    }
}

pub fn compress(data: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data)
        .take((MAX_BODY + 1) as u64)
        .read_to_end(&mut out)?;
    ensure!(out.len() <= MAX_BODY, "decompressed body is too large");
    Ok(out)
}

pub fn write_private(path: &std::path::Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().context("file has no parent directory")?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| -> Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contracts_round_trip_and_bind_cluster() {
        let mut b = Batch::default();
        b.logs.push(LogRecord {
            timestamp: now_ms(),
            record_id: "l1".into(),
            message: "hello".into(),
            severity: "ERROR".into(),
            ..Default::default()
        });
        b.metrics.push(MetricRecord {
            timestamp: now_ms(),
            record_id: "m1".into(),
            name: "cpu".into(),
            value: 1.0,
            ..Default::default()
        });
        b.events.push(EventRecord {
            timestamp: now_ms(),
            record_id: "e1".into(),
            ..Default::default()
        });
        b.validate_and_bind("cluster-a").unwrap();
        let encoded = serde_json::to_vec(&b).unwrap();
        let decoded: Batch =
            serde_json::from_slice(&decompress(&compress(&encoded).unwrap()).unwrap()).unwrap();
        assert_eq!(decoded, b);
        assert!(b.clone().validate_and_bind("cluster-b").is_err());
        b.schema_version = 2;
        assert!(b.validate_and_bind("cluster-a").is_err());

        let r = ResourceRecord::default();
        assert_eq!(
            serde_json::from_str::<ResourceRecord>(&serde_json::to_string(&r).unwrap()).unwrap(),
            r
        );
    }

    #[test]
    fn rejects_oversized_compressed_data() {
        let data = compress(&vec![0; MAX_BODY + 1]).unwrap();
        assert!(decompress(&data).is_err());
    }
}
