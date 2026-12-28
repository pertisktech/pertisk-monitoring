use crate::*;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;

pub struct TableSpec {
    pub name: &'static str,
    pub columns: &'static [&'static str],
    pub keys: &'static [&'static str],
}

const RAW_COLUMNS: &[&str] = &[
    "ts",
    "cluster_id",
    "namespace",
    "node",
    "pod",
    "record_id",
    "metric_name",
    "severity",
    "body",
    "metric_value",
    "payload",
];
const RAW_KEYS: &[&str] = &["ts", "cluster_id", "namespace", "record_id"];

pub const TABLES: &[TableSpec] = &[
    TableSpec {
        name: "pertisk_logs",
        columns: RAW_COLUMNS,
        keys: RAW_KEYS,
    },
    TableSpec {
        name: "pertisk_metrics",
        columns: RAW_COLUMNS,
        keys: RAW_KEYS,
    },
    TableSpec {
        name: "pertisk_events",
        columns: RAW_COLUMNS,
        keys: RAW_KEYS,
    },
    TableSpec {
        name: "pertisk_prom_metrics",
        columns: &[
            "ts",
            "cluster_id",
            "namespace",
            "node",
            "pod",
            "pod_uid",
            "container",
            "metric_name",
            "labels",
            "metric_type",
            "le",
            "metric_value",
        ],
        keys: &[
            "ts",
            "cluster_id",
            "namespace",
            "node",
            "pod",
            "pod_uid",
            "container",
            "metric_name",
            "labels",
            "metric_type",
            "le",
        ],
    },
    TableSpec {
        name: "pertisk_metrics_1m",
        columns: &[
            "ts",
            "series",
            "cluster_id",
            "namespace",
            "node",
            "pod",
            "metric_name",
            "severity",
            "body",
            "sample_count",
            "sum_value",
            "min_metric",
            "max_metric",
            "first_metric",
            "last_metric",
            "first_ts",
            "last_ts",
            "first_id",
            "last_id",
            "delta_sum",
            "duration_sum",
            "rate_sum",
            "rate_count",
            "payload",
        ],
        keys: &["ts", "series", "cluster_id", "namespace"],
    },
    TableSpec {
        name: "pertisk_storage_state",
        columns: &["ts", "state_key", "state_value"],
        keys: &["ts", "state_key"],
    },
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackupFile {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
    pub records: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub format_version: u32,
    pub id: String,
    pub created_at: i64,
    pub completed_at: i64,
    pub files: Vec<BackupFile>,
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn private_file(path: &Path) -> Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    Ok(o.open(path)?)
}

fn private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

type GzWriter = flate2::write::GzEncoder<BufWriter<File>>;

fn finish(w: GzWriter) -> Result<()> {
    let mut inner = w.finish()?;
    inner.flush()?;
    inner.get_ref().sync_all()?;
    Ok(())
}

fn checksum(path: &Path) -> Result<(String, u64)> {
    use sha2::{Digest, Sha256};
    let mut f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total += n as u64;
    }
    Ok((format!("{:x}", h.finalize()), total))
}

fn describe(dir: &Path, name: &str, records: u64) -> Result<BackupFile> {
    let (sha256, bytes) = checksum(&dir.join(name))?;
    Ok(BackupFile {
        name: name.into(),
        sha256,
        bytes,
        records,
    })
}

fn value_sql(v: &Value) -> Result<String> {
    Ok(match v {
        Value::Null => "NULL".into(),
        Value::String(s) => lit(s),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => bail!("unsupported value in backup"),
    })
}

struct Cleanup(Option<PathBuf>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = fs::remove_dir_all(p);
        }
    }
}

pub async fn create(
    db: &Greptime,
    metadata: &Metadata,
    root: &Path,
    timeout: Duration,
) -> Result<Manifest> {
    db.init().await?;
    db.ensure_prom().await?;
    private_dir(root)?;
    let created_at = now_ms();
    let id = format!("{}-{}", created_at, uuid::Uuid::new_v4());
    let temp = root.join(format!(".partial-{id}"));
    private_dir(&temp)?;
    let mut cleanup = Cleanup(Some(temp.clone()));

    let guard = metadata.gate.pause(timeout).await?;
    let snapshot = metadata.snapshot()?;
    let meta_name = "metadata.json.gz";
    let mut w = flate2::write::GzEncoder::new(
        BufWriter::new(private_file(&temp.join(meta_name))?),
        flate2::Compression::default(),
    );
    serde_json::to_writer(&mut w, &snapshot)?;
    finish(w)?;
    let mut files = vec![describe(&temp, meta_name, snapshot.len() as u64)?];

    for table in TABLES {
        let name = format!("{}.jsonl.gz", table.name);
        let mut w = flate2::write::GzEncoder::new(
            BufWriter::new(private_file(&temp.join(&name))?),
            flate2::Compression::default(),
        );
        let mut count = 0u64;
        let mut last: Option<Vec<Value>> = None;
        let key_indices: Vec<usize> = table
            .keys
            .iter()
            .map(|k| table.columns.iter().position(|c| c == k).unwrap())
            .collect();
        loop {
            let mut condition = String::new();
            if let Some(prev) = &last {
                let mut alternatives = Vec::new();
                for i in 0..table.keys.len() {
                    let mut parts = Vec::new();
                    for j in 0..i {
                        parts.push(format!(
                            "{} = {}",
                            table.keys[j],
                            value_sql(&prev[key_indices[j]])?
                        ));
                    }
                    parts.push(format!(
                        "{} > {}",
                        table.keys[i],
                        value_sql(&prev[key_indices[i]])?
                    ));
                    alternatives.push(format!("({})", parts.join(" AND ")));
                }
                condition = format!(" WHERE {}", alternatives.join(" OR "));
            }
            let sql = format!(
                "SELECT {} FROM {}{} ORDER BY {} LIMIT 500",
                table.columns.join(", "),
                table.name,
                condition,
                table
                    .keys
                    .iter()
                    .map(|k| format!("{k} ASC"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let rows = db.sql(&sql).await?;
            for r in &rows {
                serde_json::to_writer(&mut w, r)?;
                w.write_all(b"\n")?;
                count += 1;
            }
            if rows.len() < 500 {
                break;
            }
            last = rows.last().cloned();
        }
        finish(w)?;
        files.push(describe(&temp, &name, count)?);
    }
    let manifest = Manifest {
        format_version: 1,
        id: id.clone(),
        created_at,
        completed_at: now_ms(),
        files,
    };
    write_private(
        &temp.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;
    fs::rename(&temp, root.join(&id))?;
    cleanup.0 = None;
    File::open(root)?.sync_all()?;
    drop(guard);
    Ok(manifest)
}

pub fn read_manifest(dir: &Path) -> Result<Manifest> {
    let path = dir.join("manifest.json");
    let manifest: Manifest = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?,
    )?;
    ensure!(
        manifest.format_version == 1,
        "unsupported backup format version"
    );
    Ok(manifest)
}

pub fn verify(dir: &Path) -> Result<Manifest> {
    let manifest = read_manifest(dir)?;
    let mut expected: Vec<String> = vec!["metadata.json.gz".into()];
    expected.extend(TABLES.iter().map(|t| format!("{}.jsonl.gz", t.name)));
    ensure!(
        manifest.files.len() == expected.len(),
        "backup file list is incomplete"
    );
    for name in expected {
        let matches: Vec<_> = manifest.files.iter().filter(|f| f.name == name).collect();
        ensure!(matches.len() == 1, "backup is missing {name}");
        let f = matches[0];
        let (sha, bytes) = checksum(&dir.join(&name))?;
        ensure!(
            sha == f.sha256 && bytes == f.bytes,
            "checksum mismatch for {name}"
        );
    }
    Ok(manifest)
}

fn reader(path: &Path) -> Result<BufReader<flate2::read::GzDecoder<File>>> {
    Ok(BufReader::new(flate2::read::GzDecoder::new(File::open(
        path,
    )?)))
}

/// Restore into an empty database and metadata store. Run while the server is stopped.
pub async fn restore(db: &Greptime, metadata: &Metadata, dir: &Path) -> Result<Manifest> {
    let manifest = verify(dir)?;
    let mut data = Vec::new();
    reader(&dir.join("metadata.json.gz"))?.read_to_end(&mut data)?;
    let mut snapshot: BTreeMap<String, Value> = serde_json::from_slice(&data)?;
    ensure!(
        snapshot.get("_schema/version") == Some(&Value::String("1".into())),
        "unsupported or missing metadata schema version in backup"
    );

    // Validate every telemetry record before writing anything.
    for table in TABLES {
        let name = format!("{}.jsonl.gz", table.name);
        let mut count = 0;
        for line in reader(&dir.join(&name))?.lines() {
            let row: Vec<Value> = serde_json::from_str(&line?)?;
            ensure!(
                row.len() == table.columns.len(),
                "invalid row in backup file {name}"
            );
            for v in &row {
                value_sql(v)?;
            }
            count += 1;
        }
        let expected = manifest
            .files
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.records)
            .unwrap_or(0);
        ensure!(count == expected, "record count mismatch for {name}");
    }

    db.init().await?;
    let existing = metadata.snapshot()?;
    ensure!(
        existing.keys().all(|k| k == "_schema/version"),
        "restore requires an empty metadata store"
    );
    for table in TABLES {
        let rows = db
            .sql(&format!("SELECT COUNT(*) FROM {}", table.name))
            .await?;
        ensure!(
            rows.first().and_then(|r| r.first()).and_then(Value::as_i64) == Some(0),
            "restore requires an empty telemetry database; {} contains data",
            table.name
        );
    }

    let _guard = metadata.gate.pause(Duration::from_secs(30)).await?;
    for table in TABLES {
        let name = format!("{}.jsonl.gz", table.name);
        let mut columns = table.columns.join(", ");
        if table.name == "pertisk_metrics" {
            columns.push_str(", series");
        }
        let mut batch = Vec::new();
        let mut bytes = 0;
        for line in reader(&dir.join(&name))?.lines() {
            let row: Vec<Value> = serde_json::from_str(&line?)?;
            let mut values = row.iter().map(value_sql).collect::<Result<Vec<_>>>()?;
            if table.name == "pertisk_metrics" {
                let metric: Option<MetricRecord> = row
                    .last()
                    .and_then(Value::as_str)
                    .and_then(|payload| serde_json::from_str(payload).ok());
                match metric {
                    Some(metric) => values.push(lit(&crate::analytics::metric_series(&metric)?)),
                    None => values.push("NULL".into()),
                }
            }
            let encoded = format!("({})", values.join(", "));
            bytes += encoded.len();
            batch.push(encoded);
            if batch.len() >= 200 || bytes >= 512 * 1024 {
                db.insert_rows(table.name, &columns, std::mem::take(&mut batch))
                    .await?;
                bytes = 0;
            }
        }
        db.insert_rows(table.name, &columns, batch).await?;
    }
    // Restored sessions must not revive previously signed-out users.
    snapshot.retain(|k, _| !k.starts_with("sessions/"));
    metadata.restore_snapshot(&snapshot)?;
    Ok(manifest)
}

pub fn list(root: &Path) -> Result<Vec<Manifest>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if valid_id(&name) && entry.path().join("manifest.json").is_file() {
            out.push(read_manifest(&entry.path())?);
        }
    }
    out.sort_by_key(|m| std::cmp::Reverse(m.created_at));
    Ok(out)
}
