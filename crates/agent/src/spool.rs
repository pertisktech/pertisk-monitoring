use anyhow::{Context, Result};
use pertisk_common::{transport::TransportClient, *};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Default, Serialize, Deserialize)]
pub struct SpoolStats {
    pub dropped: u64,
    #[serde(default)]
    pub dropped_batches: u64,
}

pub struct Spool {
    dir: PathBuf,
    max_bytes: u64,
    sequence: u64,
    pub stats: SpoolStats,
    stats_dirty: bool,
    _lock: Option<File>,
}

fn is_missing(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::NotFound
}

fn remove_if_exists(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if is_missing(&e) => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot remove spool file {}", path.display())),
    }
}

fn read_if_exists(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if is_missing(&e) => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read spool file {}", path.display())),
    }
}

fn sequence_of(path: &Path) -> Option<u64> {
    if path.extension().and_then(|x| x.to_str()) != Some("batch") {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    if stem.len() != 20 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse().ok()
}

impl Spool {
    pub fn open(dir: PathBuf, max_bytes: u64) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        let mut opts = fs::OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let lock = opts.open(dir.join(".lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                anyhow::bail!("spool directory {} is used by another agent", dir.display())
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(e).context("cannot lock spool directory");
            }
        }
        let stats_path = dir.join("stats.json");
        let mut dirty = false;
        let stats = match read_if_exists(&stats_path)? {
            Some(v) => match serde_json::from_slice(&v) {
                Ok(stats) => stats,
                Err(e) => {
                    tracing::warn!("Invalid spool statistics; resetting counters: {e}");
                    dirty = true;
                    SpoolStats::default()
                }
            },
            None => SpoolStats::default(),
        };
        let mut s = Self {
            dir,
            max_bytes,
            sequence: 0,
            stats,
            stats_dirty: dirty,
            _lock: Some(lock),
        };
        // Remove incomplete writes left by a crash.
        for e in fs::read_dir(&s.dir)? {
            let e = e?;
            if e.file_name().to_string_lossy().starts_with(".tmp-") {
                remove_if_exists(&e.path())?;
            }
        }
        if let Some(last) = s.files()?.last() {
            s.sequence = sequence_of(last).unwrap_or(0).saturating_add(1);
        }
        s.enforce_limit(0)?;
        s.save_stats()?;
        Ok(s)
    }

    pub fn files(&self) -> Result<Vec<PathBuf>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if is_missing(&e) => {
                fs::create_dir_all(&self.dir)?;
                fs::read_dir(&self.dir)?
            }
            Err(e) => return Err(e.into()),
        };
        let mut files = Vec::new();
        for e in entries {
            let p = e?.path();
            if sequence_of(&p).is_some() {
                files.push(p);
            }
        }
        files.sort();
        Ok(files)
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn size(&self) -> Result<u64> {
        let mut size = 0u64;
        for f in self.files()? {
            match fs::metadata(&f) {
                Ok(m) => size = size.saturating_add(m.len()),
                Err(e) if is_missing(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(size)
    }

    fn save_stats(&mut self) -> Result<()> {
        if self.stats_dirty {
            write_private(
                &self.dir.join("stats.json"),
                &serde_json::to_vec(&self.stats)?,
            )?;
            self.stats_dirty = false;
        }
        Ok(())
    }

    fn count_drop(&mut self, records: u64) {
        self.stats.dropped = self.stats.dropped.saturating_add(records);
        self.stats.dropped_batches = self.stats.dropped_batches.saturating_add(1);
        self.stats_dirty = true;
    }

    fn discard(&mut self, path: &Path, reason: &str) -> Result<()> {
        let Some(data) = read_if_exists(path)? else {
            return Ok(());
        };
        // An unreadable batch still represents at least one lost record.
        let records = serde_json::from_slice::<Batch>(&data)
            .map(|b| b.len() as u64)
            .unwrap_or(1);
        if remove_if_exists(path)? {
            self.count_drop(records);
            tracing::warn!(
                records,
                total_dropped = self.stats.dropped,
                "Dropped agent spool data: {reason}"
            );
            self.save_stats()?;
        }
        Ok(())
    }

    fn enforce_limit(&mut self, incoming: u64) -> Result<()> {
        let mut entries = Vec::new();
        let mut size = 0u64;
        for f in self.files()? {
            match fs::metadata(&f) {
                Ok(m) => {
                    size = size.saturating_add(m.len());
                    entries.push((f, m.len()));
                }
                Err(e) if is_missing(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        for (f, len) in entries {
            if size.saturating_add(incoming) <= self.max_bytes {
                break;
            }
            self.discard(&f, "spool capacity exceeded")?;
            size = size.saturating_sub(len);
        }
        Ok(())
    }

    pub fn push(&mut self, batch: &Batch) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let data = serde_json::to_vec(batch)?;
        let limit = self.max_bytes.min(MAX_BODY as u64);
        if data.len() as u64 > limit || batch.len() > 5000 {
            if batch.len() > 1 {
                let (a, b) = split(batch);
                self.push(&a)?;
                self.push(&b)?;
                return Ok(());
            }
            self.count_drop(batch.len() as u64);
            tracing::warn!(
                records = batch.len(),
                total_dropped = self.stats.dropped,
                "Dropped telemetry that exceeds the spool or ingestion size limit"
            );
            return self.save_stats();
        }
        self.enforce_limit(data.len() as u64)?;

        // Never overwrite an existing batch, including files created before a restart.
        let path = loop {
            if self.sequence == u64::MAX {
                anyhow::bail!("spool sequence exhausted");
            }
            let p = self.dir.join(format!("{:020}.batch", self.sequence));
            self.sequence += 1;
            if !p.try_exists()? {
                break p;
            }
        };
        write_private(&path, &data)?;
        self.save_stats()?;
        Ok(())
    }

    pub async fn flush(&mut self, client: &TransportClient) -> Result<()> {
        self.flush_with(|batch| async move { deliver(client, &batch).await })
            .await
    }

    async fn flush_with<F, Fut>(&mut self, mut send: F) -> Result<()>
    where
        F: FnMut(Batch) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        self.save_stats()?;
        for path in self.files()? {
            let Some(data) = read_if_exists(&path)? else {
                continue;
            };
            let batch: Batch = match serde_json::from_slice(&data) {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!("Corrupt spool batch {}: {e}", path.display());
                    self.discard(&path, "corrupt batch")?;
                    continue;
                }
            };
            match send(batch).await {
                Ok(()) => {
                    remove_if_exists(&path)?;
                }
                Err(e) => {
                    // Permanently rejected batches must not block later telemetry.
                    let permanent = e
                        .downcast_ref::<pertisk_common::transport::HttpError>()
                        .map(|e| matches!(e.status, 400 | 413 | 422))
                        .unwrap_or(false);
                    if permanent {
                        self.discard(&path, &format!("server rejected batch: {e}"))?;
                    } else {
                        return Err(e);
                    }
                }
            }
        }
        Ok(())
    }
}

fn split(batch: &Batch) -> (Batch, Batch) {
    let mut a = Batch::default();
    let mut b = Batch::default();
    let half = batch.len() / 2;
    let mut index = 0;
    macro_rules! distribute {
        ($field:ident) => {
            for item in &batch.$field {
                if index < half {
                    a.$field.push(item.clone());
                } else {
                    b.$field.push(item.clone());
                }
                index += 1;
            }
        };
    }
    distribute!(logs);
    distribute!(metrics);
    distribute!(events);
    (a, b)
}

pub async fn deliver(client: &TransportClient, batch: &Batch) -> Result<()> {
    let result = client.post("/api/v1/ingest", batch).await?;
    tracing::info!(
        records = batch.len(),
        protocol = result.protocol,
        "Telemetry delivered"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("pertisk-spool-test-{}", uuid::Uuid::new_v4()))
    }

    fn batch(message: &str) -> Batch {
        Batch {
            logs: vec![LogRecord {
                timestamp: now_ms(),
                record_id: message.into(),
                message: message.into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn retries_same_batch_and_skips_corrupt_or_missing_files() {
        let d = dir();
        let mut s = Spool::open(d.clone(), 1024 * 1024).unwrap();
        let a = batch("a");
        let b = batch("b");
        s.push(&a).unwrap();
        s.push(&b).unwrap();

        let mut attempted = Vec::new();
        let result = s
            .flush_with(|batch| {
                attempted.push(batch.batch_id.clone());
                async { anyhow::bail!("server unavailable") }
            })
            .await;
        assert!(result.is_err());
        assert_eq!(attempted, vec![a.batch_id.clone()]);
        assert_eq!(s.files().unwrap().len(), 2);

        let corrupt = d.join(format!("{:020}.batch", 100));
        fs::write(&corrupt, b"broken").unwrap();
        let mut delivered = Vec::new();
        s.flush_with(|batch| {
            delivered.push(batch.batch_id.clone());
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert_eq!(delivered, vec![a.batch_id, b.batch_id]);
        assert!(s.files().unwrap().is_empty());
        assert_eq!(s.stats.dropped, 1);

        s.push(&batch("c")).unwrap();
        s.push(&batch("d")).unwrap();
        let files = s.files().unwrap();
        let second = files[1].clone();
        let mut count = 0;
        s.flush_with(|_| {
            count += 1;
            let _ = fs::remove_file(&second);
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert_eq!(count, 1);
        drop(s);

        let s = Spool::open(d.clone(), 1024 * 1024).unwrap();
        assert_eq!(s.stats.dropped, 1);
        drop(s);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn enforces_reduced_limits_and_exclusive_access() {
        let d = dir();
        let a = batch("a");
        let size = serde_json::to_vec(&a).unwrap().len() as u64;
        {
            let mut s = Spool::open(d.clone(), size * 3).unwrap();
            s.push(&a).unwrap();
            s.push(&a).unwrap();
            s.push(&a).unwrap();
            assert!(Spool::open(d.clone(), size * 3).is_err());
        }
        fs::write(d.join(".tmp-interrupted"), b"partial").unwrap();
        let mut s = Spool::open(d.clone(), size).unwrap();
        assert_eq!(s.files().unwrap().len(), 1);
        assert!(s.size().unwrap() <= size);
        assert_eq!(s.stats.dropped, 2);
        assert!(!d.join(".tmp-interrupted").exists());

        s.push(&batch(&"x".repeat(size as usize * 2))).unwrap();
        assert_eq!(s.stats.dropped, 3);
        assert!(s.size().unwrap() <= size);
        drop(s);
        fs::remove_dir_all(d).unwrap();
    }
}
