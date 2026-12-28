use anyhow::{Context, Result};
use pertisk_common::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const READ_LIMIT: usize = 256 * 1024;
const MAX_RECORDS: usize = 200;
const MAX_GZIP_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Signature {
    pub len: usize,
    pub hash: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Mark {
    pub identity: String,
    pub offset: u64,
    #[serde(default)]
    pub prefix: Signature,
    #[serde(default)]
    pub tail: Signature,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Checkpoint {
    pub identity: String,
    pub offset: u64,
    #[serde(default)]
    pub prefix: Signature,
    #[serde(default)]
    pub tail: Signature,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub completed: Vec<Mark>,
    #[serde(default)]
    pub pending_since: Option<i64>,
    #[serde(default)]
    pub last_timestamp: i64,
}

impl Checkpoint {
    fn mark(&self) -> Mark {
        Mark {
            identity: self.identity.clone(),
            offset: self.offset,
            prefix: self.prefix.clone(),
            tail: self.tail.clone(),
        }
    }

    fn start(source: &Source, completed: Vec<Mark>, last_timestamp: i64) -> Self {
        Self {
            identity: source.identity.clone(),
            completed,
            last_timestamp,
            ..Default::default()
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct LogState {
    pub files: BTreeMap<String, Checkpoint>,
    #[serde(default)]
    pub api: BTreeMap<String, crate::api_logs::ApiCheckpoint>,
}

fn rotated_base(name: &str) -> Option<(String, Option<String>)> {
    if name.ends_with(".log") {
        return Some((name.to_string(), None));
    }
    // Kubelet: 0.log.20261228-120000[.gz]. Logrotate: app.log.1[.gz].
    let mut search = 0;
    while let Some(i) = name[search..].find(".log.") {
        let end = search + i + 4;
        let suffix = &name[end + 1..];
        let bare = suffix.strip_suffix(".gz").unwrap_or(suffix);
        let numeric = !bare.is_empty() && bare.bytes().all(|b| b.is_ascii_digit());
        let b = bare.as_bytes();
        let timestamp = b.len() >= 15
            && b[8] == b'-'
            && b[..8].iter().all(u8::is_ascii_digit)
            && b[9..15].iter().all(u8::is_ascii_digit)
            && b[15..]
                .iter()
                .all(|b| b.is_ascii_digit() || *b == b'.' || *b == b'-');
        if numeric || timestamp {
            return Some((name[..end].to_string(), Some(suffix.to_string())));
        }
        search = end;
    }
    if let Some(base) = name.strip_suffix(".gz") {
        if base.ends_with(".log") {
            return Some((base.to_string(), Some("gz".into())));
        }
    }
    None
}

pub fn resource_for(path: &Path, node: &str, cluster: &str) -> Resource {
    let mut r = Resource {
        node: node.into(),
        cluster_id: cluster.into(),
        ..Default::default()
    };
    let pod_parts = |p: Option<&Path>| -> Option<Vec<String>> {
        let name = p?.file_name()?.to_str()?;
        let parts: Vec<String> = name.split('_').map(str::to_string).collect();
        (parts.len() >= 3).then_some(parts)
    };
    let parent = path.parent();
    let filename = path.file_name().and_then(|p| p.to_str()).unwrap_or("");
    let base = rotated_base(filename)
        .map(|(b, _)| b)
        .unwrap_or_else(|| filename.to_string());

    if let Some(parts) = pod_parts(parent) {
        r.namespace = parts[0].clone();
        r.pod = parts[1].clone();
        r.pod_uid = parts[2..].join("_");
        r.container = base.strip_suffix(".log").unwrap_or(&base).to_string();
    } else if let Some(parts) = pod_parts(parent.and_then(Path::parent)) {
        // Modern kubelet layout: <namespace>_<pod>_<uid>/<container>/<restart>.log
        r.namespace = parts[0].clone();
        r.pod = parts[1].clone();
        r.pod_uid = parts[2..].join("_");
        r.container = parent
            .and_then(Path::file_name)
            .and_then(|p| p.to_str())
            .unwrap_or("")
            .to_string();
    } else {
        r.container = base.strip_suffix(".log").unwrap_or(&base).to_string();
    }
    r
}

#[derive(Clone, Debug, Default)]
pub struct Redactor {
    fields: Vec<String>,
    patterns: Vec<crate::pattern::Pattern>,
}

fn normalize_key(key: &str) -> String {
    key.to_ascii_lowercase().replace('-', "_")
}

impl Redactor {
    pub fn parse(config: &str) -> Result<Self> {
        let config = config.trim();
        let mut r = Self::default();
        if config.is_empty() {
            return Ok(r);
        }
        let fields: Vec<String> = if config.starts_with('[') {
            serde_json::from_str(config)
                .context("PERTISK_LOG_REDACT must be a list of field names")?
        } else if config.starts_with('{') {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Spec {
                #[serde(default)]
                fields: Vec<String>,
                #[serde(default)]
                patterns: Vec<String>,
            }
            let spec: Spec =
                serde_json::from_str(config).context("invalid PERTISK_LOG_REDACT configuration")?;
            for p in spec.patterns {
                r.patterns.push(
                    crate::pattern::Pattern::new(&p)
                        .context("invalid PERTISK_LOG_REDACT pattern")?,
                );
            }
            spec.fields
        } else {
            config.split(',').map(str::to_string).collect()
        };
        for f in fields {
            let f = normalize_key(f.trim());
            anyhow::ensure!(!f.is_empty(), "PERTISK_LOG_REDACT contains an empty field");
            r.fields.push(f);
        }
        Ok(r)
    }

    fn sensitive(&self, key: &str) -> bool {
        let k = normalize_key(key);
        [
            "password",
            "passwd",
            "secret",
            "token",
            "authorization",
            "api_key",
            "apikey",
            "cookie",
        ]
        .iter()
        .any(|s| k.contains(s))
            || self.fields.iter().any(|s| k.contains(s))
    }

    fn value(&self, v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    if self.sensitive(k) {
                        *v = serde_json::Value::String("[REDACTED]".into());
                    } else {
                        self.value(v);
                    }
                }
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(|v| self.value(v)),
            serde_json::Value::String(s) => {
                *s = self.text(s);
            }
            _ => {}
        }
    }

    fn patterns(&self, text: &str) -> String {
        if self.patterns.is_empty() {
            return text.to_string();
        }
        text.split('\n')
            .map(|line| {
                if self.patterns.iter().any(|p| p.is_match(line)) {
                    "[REDACTED]".to_string()
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn text(&self, message: &str) -> String {
        let message = self.patterns(message);
        message
            .split('\n')
            .map(|line| self.line(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn line(&self, message: &str) -> String {
        let mut out: Vec<String> = Vec::new();
        let mut redact_next = false;
        let mut redact_rest = false;
        let words: Vec<&str> = message.split(' ').collect();
        let mut i = 0;
        while i < words.len() {
            let word = words[i];
            i += 1;
            if redact_rest {
                if out.last().map(|s| s != "[REDACTED]").unwrap_or(true) {
                    out.push("[REDACTED]".into());
                }
                continue;
            }
            if redact_next {
                let lower = word.to_ascii_lowercase();
                if matches!(lower.as_str(), "bearer" | "basic") {
                    out.push(word.to_string());
                    continue;
                }
                out.push("[REDACTED]".to_string());
                redact_next = false;
                continue;
            }
            if let Some((k, v)) = word.split_once('=') {
                if self.sensitive(k) {
                    out.push(format!("{k}=[REDACTED]"));
                    // Consume quoted values containing spaces.
                    if let Some(q) = v.chars().next().filter(|c| *c == '"' || *c == '\'') {
                        if !(v.len() > 1 && v.ends_with(q)) {
                            while i < words.len() {
                                let done = words[i].contains(q);
                                i += 1;
                                if done {
                                    break;
                                }
                            }
                        }
                    }
                    continue;
                }
            }
            if let Some((k, v)) = word.split_once(':') {
                let key = k.trim_matches(|c: char| matches!(c, '"' | '\'' | '{' | ','));
                if !key.is_empty() && self.sensitive(key) {
                    let nk = normalize_key(key);
                    if nk.contains("authorization") || nk.contains("cookie") {
                        out.push(format!("{k}:"));
                        redact_rest = true;
                        continue;
                    }
                    if v.is_empty() {
                        out.push(word.to_string());
                        redact_next = true;
                    } else {
                        out.push(format!("{k}:[REDACTED]"));
                    }
                    continue;
                }
            }
            if word.eq_ignore_ascii_case("bearer") {
                redact_next = true;
            }
            out.push(word.to_string());
        }
        out.join(" ")
    }

    pub fn redact(&self, message: &str) -> String {
        if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(message) {
            if v.is_object() || v.is_array() {
                self.value(&mut v);
                return v.to_string();
            }
        }
        self.text(message)
    }

    pub fn apply(&self, log: &mut LogRecord) {
        log.message = self.redact(&log.message);
        for (k, v) in &mut log.attributes {
            if self.sensitive(k) {
                *v = serde_json::Value::String("[REDACTED]".into());
            } else {
                self.value(v);
            }
        }
        if !log.trace_id.is_empty() {
            log.trace_id = self.patterns(&log.trace_id);
        }
    }
}

pub fn parse_message(
    raw: &str,
    timestamp: i64,
    stream: &str,
    resource: Resource,
    id: String,
) -> LogRecord {
    parse_with(&Redactor::default(), raw, timestamp, stream, resource, id)
}

pub fn parse_with(
    redactor: &Redactor,
    raw: &str,
    timestamp: i64,
    stream: &str,
    resource: Resource,
    id: String,
) -> LogRecord {
    let redacted = redactor.redact(raw);
    let mut log = LogRecord {
        timestamp,
        record_id: id,
        observed_timestamp: now_ms(),
        resource,
        severity: "info".into(),
        stream: stream.into(),
        message: redacted.clone(),
        ..Default::default()
    };
    if let Ok(serde_json::Value::Object(mut obj)) =
        serde_json::from_str::<serde_json::Value>(&redacted)
    {
        let level = ["level", "severity", "lvl"]
            .iter()
            .find_map(|k| obj.get(*k).and_then(|v| v.as_str()))
            .unwrap_or("info");
        log.severity = normalize_severity(level);
        if let Some(msg) = ["message", "msg"]
            .iter()
            .find_map(|k| obj.get(*k).and_then(|v| v.as_str()))
        {
            log.message = msg.to_string();
        }
        if let Some(t) = obj
            .get("trace_id")
            .or_else(|| obj.get("traceId"))
            .and_then(|v| v.as_str())
        {
            log.trace_id = t.to_string();
        }
        obj.remove("message");
        log.attributes = obj.into_iter().collect();
    } else {
        let lower = redacted.to_ascii_lowercase();
        let first_words: Vec<_> = lower
            .split_whitespace()
            .take(4)
            .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
            .collect();
        for w in first_words {
            if matches!(
                w,
                "error" | "fatal" | "panic" | "warn" | "warning" | "debug" | "trace"
            ) {
                log.severity = normalize_severity(w);
                break;
            }
        }
    }
    log
}

#[derive(Clone, Debug, Default)]
pub enum Multiline {
    #[default]
    Off,
    Stacktrace,
    Start(crate::pattern::Pattern),
    Continuation(crate::pattern::Pattern),
}

impl Multiline {
    pub fn parse(config: &str) -> Result<Self> {
        let c = config.trim();
        Ok(match c {
            "" | "off" | "false" | "none" => Self::Off,
            "stacktrace" | "true" | "on" => Self::Stacktrace,
            _ => {
                if let Some(p) = c.strip_prefix("start:") {
                    Self::Start(crate::pattern::Pattern::new(p)?)
                } else if let Some(p) = c.strip_prefix("continue:") {
                    Self::Continuation(crate::pattern::Pattern::new(p)?)
                } else {
                    anyhow::bail!(
                        "PERTISK_LOG_MULTILINE must be off, stacktrace, start:<pattern>, or continue:<pattern>"
                    );
                }
            }
        })
    }

    pub fn enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn continues(&self, previous: &str, line: &str) -> bool {
        match self {
            Self::Off => false,
            Self::Start(p) => !p.is_match(line),
            Self::Continuation(p) => p.is_match(line),
            Self::Stacktrace => {
                let t = line.trim_start();
                line.starts_with([' ', '\t'])
                    || t.starts_with("Caused by:")
                    || t.starts_with("Suppressed:")
                    || t.starts_with("... ")
                    || t.starts_with("goroutine ") && previous.contains("panic:")
                    || previous.starts_with("Traceback (most recent call last)")
                        && (t.contains("Error") || t.contains("Exception"))
                    || (t.contains("Exception:") || t.contains("Error:"))
                        && previous
                            .lines()
                            .last()
                            .map(|l| l.trim_start().starts_with("at "))
                            .unwrap_or(false)
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub redactor: Redactor,
    pub multiline: Multiline,
    pub multiline_timeout_ms: i64,
}

impl Options {
    fn timeout(&self) -> i64 {
        if self.multiline_timeout_ms > 0 {
            self.multiline_timeout_ms
        } else {
            5000
        }
    }
}

fn identity(path: &Path, file: &File) -> Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        let _ = path;
        Ok(format!("{}:{}", m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(path.to_string_lossy().into_owned())
    }
}

#[derive(Clone, Debug)]
struct Candidate {
    path: PathBuf,
    suffix: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Group {
    pub path: PathBuf,
    candidates: Vec<Candidate>,
}

fn rotation_order(c: &Candidate) -> (u8, i64, String, u8) {
    match &c.suffix {
        None => (3, 0, String::new(), 0),
        Some(s) => {
            let compressed = u8::from(s.ends_with("gz"));
            let bare = s.strip_suffix(".gz").unwrap_or(s);
            if let Ok(n) = bare.parse::<i64>() {
                // logrotate: .3 is older than .2, which is older than .1.
                (1, -n, String::new(), compressed)
            } else if s == "gz" {
                (0, 0, String::new(), compressed)
            } else {
                (2, 0, bare.to_string(), compressed)
            }
        }
    }
}

fn scan(
    dir: &Path,
    depth: usize,
    groups: &mut BTreeMap<PathBuf, Group>,
    only: Option<&Path>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("cannot list {}", dir.display())),
    };
    for e in entries {
        let e = match e {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let p = e.path();
        let t = match e.file_type() {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if t.is_dir() && depth < 2 && only.is_none() {
            if let Err(err) = scan(&p, depth + 1, groups, None) {
                tracing::warn!("Cannot discover container logs: {err:#}");
            }
        } else if t.is_file() {
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some((base, suffix)) = rotated_base(name) {
                let logical = dir.join(base);
                if only.map(|o| o != logical).unwrap_or(false) {
                    continue;
                }
                groups
                    .entry(logical.clone())
                    .or_insert_with(|| Group {
                        path: logical,
                        candidates: Vec::new(),
                    })
                    .candidates
                    .push(Candidate { path: p, suffix });
            }
        }
    }
    Ok(())
}

pub fn discover_groups(root: &Path) -> Result<Vec<Group>> {
    let mut groups = BTreeMap::new();
    match std::fs::metadata(root) {
        Ok(m) if m.is_file() => {
            let parent = root
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            scan(parent, 0, &mut groups, Some(root))?;
            if groups.is_empty() {
                groups.insert(
                    root.to_path_buf(),
                    Group {
                        path: root.to_path_buf(),
                        candidates: vec![Candidate {
                            path: root.to_path_buf(),
                            suffix: None,
                        }],
                    },
                );
            }
        }
        Ok(_) => scan(root, 0, &mut groups, None)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut out: Vec<Group> = groups.into_values().collect();
    for g in &mut out {
        g.candidates.sort_by_key(rotation_order);
    }
    // Read container restarts in numeric order.
    out.sort_by_key(|g| {
        let parent = g.path.parent().unwrap_or(Path::new("")).to_path_buf();
        let name = g
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let number = name
            .strip_suffix(".log")
            .and_then(|n| n.parse::<u64>().ok());
        (parent, number, name)
    });
    Ok(out)
}

struct Source {
    path: PathBuf,
    file: File,
    compressed: bool,
    identity: String,
    rotated: bool,
    cache: Option<Vec<u8>>,
}

impl Source {
    fn open(c: &Candidate) -> Result<Self> {
        let file = File::open(&c.path)?;
        let identity = identity(&c.path, &file)?;
        Ok(Self {
            path: c.path.clone(),
            file,
            compressed: c.path.extension().and_then(|e| e.to_str()) == Some("gz"),
            identity,
            rotated: c.suffix.is_some(),
            cache: None,
        })
    }

    fn read_at(&mut self, offset: u64, max: usize) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        if self.compressed {
            if self.cache.is_none() {
                self.file.seek(SeekFrom::Start(0))?;
                let mut cache = Vec::new();
                flate2::read::MultiGzDecoder::new(&mut self.file)
                    .take(16 * 1024 * 1024 + 1)
                    .read_to_end(&mut cache)?;
                self.cache = Some(cache);
            }
            let cache = self.cache.as_ref().unwrap();
            if cache.len() <= 16 * 1024 * 1024 {
                if offset < cache.len() as u64 {
                    let start = offset as usize;
                    let end = cache.len().min(start.saturating_add(max));
                    data.extend_from_slice(&cache[start..end]);
                }
                return Ok(data);
            }
            anyhow::ensure!(
                offset.saturating_add(max as u64) <= MAX_GZIP_BYTES,
                "compressed log {} exceeds decompression limit",
                self.path.display()
            );
            self.file.seek(SeekFrom::Start(0))?;
            let mut decoder = flate2::read::MultiGzDecoder::new(&mut self.file);
            let skipped = std::io::copy(&mut decoder.by_ref().take(offset), &mut std::io::sink())?;
            if skipped < offset {
                return Ok(data);
            }
            decoder.take(max as u64).read_to_end(&mut data)?;
        } else {
            self.file.seek(SeekFrom::Start(offset))?;
            (&mut self.file).take(max as u64).read_to_end(&mut data)?;
        }
        Ok(data)
    }

    fn signature(&mut self, start: u64, len: usize) -> Result<Signature> {
        if len == 0 {
            return Ok(Signature::default());
        }
        let data = self.read_at(start, len)?;
        Ok(Signature {
            len: data.len(),
            hash: hash(&data),
        })
    }

    fn matches(&mut self, mark: &Mark) -> Result<bool> {
        if !self.compressed && self.file.metadata()?.len() < mark.offset {
            return Ok(false);
        }
        if mark.prefix.len > 0 && self.signature(0, mark.prefix.len)? != mark.prefix {
            return Ok(false);
        }
        if mark.tail.len > 0 {
            let start = mark.offset.saturating_sub(mark.tail.len as u64);
            if self.signature(start, mark.tail.len)? != mark.tail {
                return Ok(false);
            }
        }
        if self.compressed && mark.offset > 0 && mark.prefix.len == 0 {
            // Legacy compressed checkpoints cannot occur because legacy agents ignored gzip.
            return Ok(false);
        }
        Ok(true)
    }

    fn update(&mut self, cp: &mut Checkpoint) -> Result<()> {
        cp.identity = self.identity.clone();
        cp.prefix = self.signature(0, cp.offset.min(256) as usize)?;
        let tail_len = cp.offset.min(64) as usize;
        cp.tail = self.signature(cp.offset - tail_len as u64, tail_len)?;
        Ok(())
    }
}

fn completed(source: &mut Source, marks: &[Mark]) -> Result<bool> {
    for m in marks {
        if source.identity == m.identity {
            if source.matches(m)? {
                return Ok(true);
            }
        } else if source.rotated && m.prefix.len > 0 && source.matches(m)? {
            // The completed file was compressed or copied.
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug, Clone)]
struct Entry {
    text: String,
    timestamp: i64,
    stream: String,
    start: usize,
    end: usize,
}

pub struct Step {
    pub records: Vec<LogRecord>,
    pub checkpoint: Checkpoint,
    pub more: bool,
}

#[derive(Default)]
pub struct Tailer {
    pub options: Options,
    retained: BTreeMap<String, Source>,
}

impl Tailer {
    pub fn new(options: Options) -> Self {
        Self {
            options,
            retained: BTreeMap::new(),
        }
    }

    pub fn retained_missing(&self, present: &std::collections::BTreeSet<String>) -> Vec<Group> {
        self.retained
            .keys()
            .filter(|k| !present.contains(*k))
            .map(|k| Group {
                path: PathBuf::from(k),
                candidates: Vec::new(),
            })
            .collect()
    }

    pub fn forget(&mut self, key: &str) {
        self.retained.remove(key);
    }

    pub fn step(
        &mut self,
        group: &Group,
        previous: Option<&Checkpoint>,
        node: &str,
        cluster: &str,
    ) -> Result<Step> {
        let key = group.path.to_string_lossy().to_string();
        let mut sources = Vec::new();
        for c in &group.candidates {
            match Source::open(c) {
                Ok(s) => sources.push(s),
                Err(e)
                    if e.downcast_ref::<std::io::Error>()
                        .map(|e| e.kind() == std::io::ErrorKind::NotFound)
                        .unwrap_or(false) =>
                {
                    // Rotation changed the directory after discovery. Retry next cycle.
                    return Err(e);
                }
                Err(e) => return Err(e),
            }
        }

        if let Some(prev) = previous {
            if !sources.iter().any(|s| s.identity == prev.identity) {
                if let Some(old) = self.retained.remove(&key) {
                    if old.identity == prev.identity {
                        // Prefer a compressed replacement only if the retained handle is unusable.
                        let mut old = old;
                        old.rotated = true;
                        let mut compressed_exists = false;
                        for s in &mut sources {
                            if s.compressed && s.matches(&prev.mark()).unwrap_or(false) {
                                compressed_exists = true;
                                break;
                            }
                        }
                        if !compressed_exists {
                            // Insert before the first file that has not already been completed.
                            let mut index = sources.len();
                            for (i, s) in sources.iter_mut().enumerate() {
                                if !completed(s, &prev.completed).unwrap_or(false) {
                                    index = i;
                                    break;
                                }
                            }
                            sources.insert(index, old);
                        }
                    }
                }
            }
        }

        if sources.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("log file {} disappeared", group.path.display()),
            )
            .into());
        }

        let mut cp = match previous {
            Some(p) => p.clone(),
            None => {
                let active = sources.iter().position(|s| !s.rotated);
                let index = active.unwrap_or(0);
                let mut marks = Vec::new();
                for s in sources.iter_mut().take(index) {
                    // Historical rotated files predate the first collection.
                    let mut m = Checkpoint::start(s, Vec::new(), 0);
                    let len = if s.compressed {
                        match s.read_at(0, 256) {
                            Ok(d) => d.len() as u64,
                            Err(_) => 0,
                        }
                    } else {
                        s.file.metadata()?.len()
                    };
                    m.offset = len;
                    if s.update(&mut m).is_ok() {
                        marks.push(m.mark());
                    }
                }
                Checkpoint::start(&sources[index], marks, 0)
            }
        };

        let mut index = None;
        if previous.is_some() {
            // First match the original inode.
            for (i, s) in sources.iter_mut().enumerate() {
                if s.identity == cp.identity && s.matches(&cp.mark())? {
                    index = Some(i);
                    break;
                }
            }
            // Then match a renamed, compressed, or copy-truncated file by content.
            if index.is_none() && cp.prefix.len > 0 {
                for (i, s) in sources.iter_mut().enumerate() {
                    if s.rotated
                        && !completed(s, &cp.completed)?
                        && s.matches(&cp.mark()).unwrap_or(false)
                    {
                        index = Some(i);
                        break;
                    }
                }
            }
            if index.is_none() {
                let same_inode = sources.iter().position(|s| s.identity == cp.identity);
                if let Some(i) = same_inode {
                    // In-place truncation.
                    let mut next =
                        Checkpoint::start(&sources[i], cp.completed.clone(), cp.last_timestamp);
                    next.generation = cp.generation.wrapping_add(1);
                    cp = next;
                    index = Some(i);
                } else {
                    // The previous file was removed. Continue with the oldest unread file.
                    let mut next_index = None;
                    for (i, s) in sources.iter_mut().enumerate() {
                        if !completed(s, &cp.completed)? {
                            next_index = Some(i);
                            break;
                        }
                    }
                    let i = next_index.unwrap_or(sources.len() - 1);
                    tracing::debug!(
                        "Previous log file for {} is unavailable; continuing with {}",
                        group.path.display(),
                        sources[i].path.display()
                    );
                    let mut next =
                        Checkpoint::start(&sources[i], cp.completed.clone(), cp.last_timestamp);
                    next.generation = cp.generation.wrapping_add(1);
                    cp = next;
                    index = Some(i);
                }
            }
        }
        let mut i = index.unwrap_or(0);

        // A legacy checkpoint may refer to an empty file whose inode was reused.
        let final_file = i + 1 < sources.len() || sources[i].rotated;
        let source = &mut sources[i];
        let offset = cp.offset;
        let mut data = source.read_at(offset, READ_LIMIT)?;
        let eof = if data.len() < READ_LIMIT {
            true
        } else {
            source.read_at(offset + data.len() as u64, 1)?.is_empty()
        };

        // If a rotated file is already drained, move to its successor.
        if final_file && data.is_empty() && i + 1 < sources.len() {
            let next = advance(&mut sources, i, &cp)?;
            i = next.0;
            cp = next.1;
            self.retain(key, &sources[i])?;
            return Ok(Step {
                records: Vec::new(),
                checkpoint: cp,
                more: true,
            });
        }

        let resource = resource_for(&group.path, node, cluster);
        let parsed = parse_chunk(
            &mut data,
            &group.path,
            &cp,
            final_file && eof,
            eof,
            &resource,
            &self.options,
        );
        cp.offset = offset + parsed.consumed as u64;
        cp.pending_since = parsed.pending_since;
        for r in &parsed.records {
            cp.last_timestamp = cp.last_timestamp.max(r.timestamp);
        }
        sources[i].update(&mut cp)?;

        let drained = eof && parsed.consumed == data.len();
        let mut more = !drained && parsed.consumed > 0;
        if final_file && drained && i + 1 < sources.len() {
            let next = advance(&mut sources, i, &cp)?;
            i = next.0;
            cp = next.1;
            more = true;
        }
        self.retain(key, &sources[i])?;
        Ok(Step {
            records: parsed.records,
            checkpoint: cp,
            more,
        })
    }

    fn retain(&mut self, key: String, source: &Source) -> Result<()> {
        if source.compressed {
            self.retained.remove(&key);
        } else {
            self.retained.insert(
                key,
                Source {
                    path: source.path.clone(),
                    file: source.file.try_clone()?,
                    compressed: false,
                    identity: source.identity.clone(),
                    rotated: source.rotated,
                    cache: None,
                },
            );
        }
        Ok(())
    }
}

fn advance(sources: &mut [Source], i: usize, cp: &Checkpoint) -> Result<(usize, Checkpoint)> {
    let mut marks = cp.completed.clone();
    marks.push(cp.mark());

    // Keep marks only for files that still exist.
    let mut kept = Vec::new();
    for m in marks {
        let mut exists = false;
        for s in sources.iter_mut() {
            if completed(s, std::slice::from_ref(&m)).unwrap_or(false) {
                exists = true;
                break;
            }
        }
        if exists {
            kept.push(m);
        }
    }

    let mut next = i + 1;
    while next < sources.len() {
        if !completed(&mut sources[next], &kept)? {
            break;
        }
        next += 1;
    }
    if next >= sources.len() {
        // All remaining candidates duplicate completed content.
        let last = sources.len() - 1;
        let mut end = cp.clone();
        end.completed = kept;
        return Ok((last, end));
    }
    let mut checkpoint = Checkpoint::start(&sources[next], kept, cp.last_timestamp);
    checkpoint.generation = cp.generation;
    Ok((next, checkpoint))
}

struct Parsed {
    records: Vec<LogRecord>,
    consumed: usize,
    pending_since: Option<i64>,
}

fn parse_chunk(
    data: &mut [u8],
    path: &Path,
    cp: &Checkpoint,
    finish: bool,
    eof: bool,
    resource: &Resource,
    options: &Options,
) -> Parsed {
    let mut entries: Vec<Entry> = Vec::new();
    let mut partial: BTreeMap<String, Entry> = BTreeMap::new();
    let mut consumed = 0usize;
    let mut limited = false;

    while consumed < data.len() {
        let rest = &data[consumed..];
        let newline = rest.iter().position(|b| *b == b'\n');
        let (length, width) = match newline {
            Some(end) => (end, end + 1),
            None if finish => (rest.len(), rest.len()),
            None if consumed == 0 && data.len() == READ_LIMIT => (rest.len(), rest.len()),
            None => break,
        };
        let start = consumed;
        let line = String::from_utf8_lossy(&rest[..length]);
        let line = line.trim_end_matches('\r');
        consumed += width;

        let mut pieces = line.splitn(4, ' ');
        let ts = pieces.next().unwrap_or("");
        let stream = pieces.next().unwrap_or("");
        let flag = pieces.next().unwrap_or("");
        let content = pieces.next().unwrap_or("");
        let parsed_ts = chrono::DateTime::parse_from_rfc3339(ts)
            .ok()
            .map(|t| t.timestamp_millis());
        let tag = flag.split(':').next().unwrap_or("");

        if let (Some(timestamp), true, true) = (
            parsed_ts,
            matches!(stream, "stdout" | "stderr"),
            matches!(tag, "P" | "F"),
        ) {
            if tag == "P" {
                let entry = partial.entry(stream.to_string()).or_insert_with(|| Entry {
                    text: String::new(),
                    timestamp,
                    stream: stream.to_string(),
                    start,
                    end: consumed,
                });
                entry.text.push_str(content);
                entry.end = consumed;
            } else if let Some(mut previous) = partial.remove(stream) {
                previous.text.push_str(content);
                previous.end = consumed;
                entries.push(previous);
            } else {
                entries.push(Entry {
                    text: content.to_string(),
                    timestamp,
                    stream: stream.to_string(),
                    start,
                    end: consumed,
                });
            }
        } else {
            entries.push(Entry {
                text: line.to_string(),
                timestamp: now_ms(),
                stream: "stdout".into(),
                start,
                end: consumed,
            });
        }
        if entries.len() >= MAX_RECORDS {
            limited = true;
            break;
        }
    }

    let full = data.len() == READ_LIMIT || limited;
    if !partial.is_empty() {
        let first_partial = partial.values().map(|p| p.start).min().unwrap_or(0);
        if finish || (full && first_partial == 0) {
            entries.extend(partial.into_values());
            entries.sort_by_key(|e| e.start);
        } else {
            consumed = consumed.min(first_partial);
            entries.retain(|e| e.end <= consumed && e.start < first_partial);
        }
    }

    // Group multiline entries independently per stream would reorder records;
    // keep consecutive lines from the same stream together.
    let mut groups: Vec<Entry> = Vec::new();
    for entry in entries {
        if let Some(last) = groups.last_mut() {
            if last.stream == entry.stream
                && options.multiline.enabled()
                && last.text.len() + entry.text.len() < READ_LIMIT
                && options.multiline.continues(&last.text, &entry.text)
            {
                last.text.push('\n');
                last.text.push_str(&entry.text);
                last.end = last.end.max(entry.end);
                continue;
            }
        }
        groups.push(entry);
    }

    let mut pending_since = None;
    if options.multiline.enabled() && !finish && !groups.is_empty() {
        let now = now_ms();
        let since = cp.pending_since.unwrap_or(now);
        let last = groups.last().unwrap();
        let expired = now.saturating_sub(since) >= options.timeout();
        let must_progress = last.start == 0 && (full || !eof && data.len() == READ_LIMIT);
        if !expired && !must_progress {
            // Hold the last entry so continuation lines in the next read can join it.
            if last.start > 0 || !full {
                consumed = consumed.min(last.start);
                groups.pop();
                pending_since = Some(since);
            }
        } else if full && last.start > 0 && !expired {
            // Preserve the boundary when the read stopped because of a limit.
            consumed = consumed.min(last.start);
            groups.pop();
            pending_since = Some(since);
        }
    }

    // A pending multiline timer must refer to the same starting offset.
    if pending_since.is_some() && consumed > 0 {
        pending_since = Some(now_ms());
    }

    let records = groups
        .into_iter()
        .map(|e| {
            let absolute = cp.offset + e.start as u64;
            let id = if cp.generation == 0 {
                hash(format!(
                    "{}:{}:{}:{}",
                    path.display(),
                    cp.identity,
                    absolute,
                    e.text
                ))
            } else {
                hash(format!(
                    "{}:{}:{}:{}:{}",
                    path.display(),
                    cp.identity,
                    cp.generation,
                    absolute,
                    e.text
                ))
            };
            parse_with(
                &options.redactor,
                &e.text,
                e.timestamp,
                &e.stream,
                resource.clone(),
                id,
            )
        })
        .collect();

    Parsed {
        records,
        consumed,
        pending_since,
    }
}

#[cfg(test)]
pub fn read_file(
    path: &Path,
    checkpoint: Option<&Checkpoint>,
    node: &str,
    cluster: &str,
) -> Result<(Vec<LogRecord>, Checkpoint)> {
    let groups = discover_groups(path)?;
    let group = groups.first().context("log file not found")?;
    let mut tailer = Tailer::default();
    let step = tailer.step(group, checkpoint, node, cluster)?;
    Ok((step.records, step.checkpoint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_partial_lines_and_truncation() {
        let dir = std::env::temp_dir().join(format!("pertisk-log-{}", uuid::Uuid::new_v4()));
        let pod = dir.join("default_web-1_uid1");
        std::fs::create_dir_all(&pod).unwrap();
        let p = pod.join("app.log");
        std::fs::write(
            &p,
            "2026-12-28T00:00:00Z stdout P {\"level\":\"error\",\n2026-12-28T00:00:00Z stdout F \"message\":\"failed\",\"password\":\"abc\"}\nunfinished",
        )
        .unwrap();
        let (logs, cp) = read_file(&p, None, "node", "cluster").unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].severity, "error");
        assert_eq!(logs[0].resource.pod, "web-1");
        assert_eq!(logs[0].attributes["password"], "[REDACTED]");
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b" line\n").unwrap();
        let (logs, cp) = read_file(&p, Some(&cp), "node", "cluster").unwrap();
        assert_eq!(logs[0].message, "unfinished line");
        std::fs::write(&p, "new\n").unwrap();
        let (logs, _) = read_file(&p, Some(&cp), "node", "cluster").unwrap();
        assert_eq!(logs[0].message, "new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    struct Fixture {
        root: PathBuf,
        file: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("pertisk-logs-{}", uuid::Uuid::new_v4()));
            let dir = root.join("default_web_uid").join("app");
            std::fs::create_dir_all(&dir).unwrap();
            Self {
                file: dir.join("0.log"),
                root,
            }
        }

        fn rotated(&self, suffix: &str) -> PathBuf {
            PathBuf::from(format!("{}.{suffix}", self.file.display()))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn collect(f: &Fixture, t: &mut Tailer, cp: &mut Option<Checkpoint>) -> Vec<String> {
        let mut out = Vec::new();
        for _ in 0..20 {
            let groups = discover_groups(&f.root).unwrap();
            let step = t.step(&groups[0], cp.as_ref(), "node", "cluster").unwrap();
            out.extend(step.records.into_iter().map(|r| r.message));
            *cp = Some(step.checkpoint);
            if !step.more {
                break;
            }
        }
        out
    }

    fn cri(text: &str) -> String {
        format!("2026-12-28T00:00:00Z stdout F {text}\n")
    }

    #[test]
    fn drains_multiple_rotations_before_replacement() {
        let f = Fixture::new();
        let mut t = Tailer::default();
        let mut cp = None;
        std::fs::write(&f.file, cri("one")).unwrap();
        assert_eq!(collect(&f, &mut t, &mut cp), ["one"]);

        std::fs::OpenOptions::new()
            .append(true)
            .open(&f.file)
            .unwrap()
            .write_all(cri("two").as_bytes())
            .unwrap();
        std::fs::rename(&f.file, f.rotated("20261228-000001")).unwrap();
        std::fs::write(&f.file, cri("three")).unwrap();
        std::fs::rename(&f.file, f.rotated("20261228-000002")).unwrap();
        std::fs::write(&f.file, cri("four")).unwrap();

        // Restore checkpoints as after an agent restart.
        let encoded = serde_json::to_vec(&cp).unwrap();
        cp = serde_json::from_slice(&encoded).unwrap();
        let mut restarted = Tailer::default();
        assert_eq!(
            collect(&f, &mut restarted, &mut cp),
            ["two", "three", "four"]
        );
        assert!(collect(&f, &mut restarted, &mut cp).is_empty());

        let r = resource_for(&f.file, "node", "cluster");
        assert_eq!(r.pod, "web");
        assert_eq!(r.pod_uid, "uid");
        assert_eq!(r.container, "app");
    }

    #[test]
    fn reads_compressed_rotations_and_copytruncate() {
        let f = Fixture::new();
        let mut t = Tailer::default();
        let mut cp = None;
        std::fs::write(&f.file, cri("first")).unwrap();
        collect(&f, &mut t, &mut cp);

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all((cri("first") + &cri("compressed tail")).as_bytes())
            .unwrap();
        std::fs::write(f.rotated("20261228-000001.gz"), encoder.finish().unwrap()).unwrap();
        std::fs::remove_file(&f.file).unwrap();
        std::fs::write(&f.file, cri("replacement")).unwrap();
        t = Tailer::default();
        assert_eq!(
            collect(&f, &mut t, &mut cp),
            ["compressed tail", "replacement"]
        );

        let old = cri("replacement") + &cri("copied tail");
        std::fs::write(f.rotated("1"), old).unwrap();
        std::fs::write(&f.file, cri("after truncation")).unwrap();
        assert_eq!(
            collect(&f, &mut t, &mut cp),
            ["copied tail", "after truncation"]
        );

        // Truncation followed by regrowth beyond the previous offset.
        std::fs::write(
            &f.file,
            cri("completely different content that is longer than before"),
        )
        .unwrap();
        assert_eq!(
            collect(&f, &mut t, &mut cp),
            ["completely different content that is longer than before"]
        );
    }

    #[test]
    fn combines_multiline_and_redacts_configured_fields() {
        let f = Fixture::new();
        let mut t = Tailer::new(Options {
            multiline: Multiline::parse("stacktrace").unwrap(),
            redactor: Redactor::parse("email,customer_id").unwrap(),
            multiline_timeout_ms: 5000,
        });
        let mut cp = None;
        std::fs::write(&f.file, cri("ERROR failed") + &cri("  at service.call()")).unwrap();
        assert!(collect(&f, &mut t, &mut cp).is_empty());
        std::fs::OpenOptions::new()
            .append(true)
            .open(&f.file)
            .unwrap()
            .write_all(
                (cri("Caused by: bad input")
                    + &cri(
                        r#"{"message":"ok","email":"a@example.com","nested":{"customer-id":4}}"#,
                    ))
                    .as_bytes(),
            )
            .unwrap();
        let out = collect(&f, &mut t, &mut cp);
        assert_eq!(
            out[0],
            "ERROR failed\n  at service.call()\nCaused by: bad input"
        );
        cp.as_mut().unwrap().pending_since = Some(now_ms() - 10_000);
        let out = collect(&f, &mut t, &mut cp);
        assert_eq!(out, ["ok"]);

        let r = Redactor::parse(r#"{"fields":["email"],"patterns":["private-[0-9]+"]}"#).unwrap();
        assert_eq!(r.redact("email=a@example.com ok"), "email=[REDACTED] ok");
        assert_eq!(r.redact("private-123"), "[REDACTED]");
        let j: serde_json::Value =
            serde_json::from_str(&r.redact(r#"{"email":"x","password":"y","keep":1}"#)).unwrap();
        assert_eq!(j["email"], "[REDACTED]");
        assert_eq!(j["password"], "[REDACTED]");
        assert_eq!(j["keep"], 1);
    }

    #[test]
    fn handles_malformed_bytes_and_legacy_checkpoints() {
        let f = Fixture::new();
        std::fs::write(
            &f.file,
            b"\xff\xfe invalid\n2026-12-28T00:00:00Z stderr F problem\n",
        )
        .unwrap();
        let (records, cp) = read_file(&f.file, None, "n", "c").unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].stream, "stderr");
        let legacy = serde_json::json!({"identity":cp.identity,"offset":cp.offset});
        let legacy: Checkpoint = serde_json::from_value(legacy).unwrap();
        let (records, _) = read_file(&f.file, Some(&legacy), "n", "c").unwrap();
        assert!(records.is_empty());
    }

    #[test]
    fn drains_deleted_file_from_retained_handle() {
        let f = Fixture::new();
        let mut t = Tailer::default();
        let mut cp = None;
        std::fs::write(&f.file, cri("start")).unwrap();
        collect(&f, &mut t, &mut cp);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&f.file)
            .unwrap()
            .write_all(cri("last").as_bytes())
            .unwrap();
        std::fs::remove_file(&f.file).unwrap();
        let missing = t.retained_missing(&Default::default());
        assert_eq!(missing.len(), 1);
        let step = t.step(&missing[0], cp.as_ref(), "n", "c").unwrap();
        assert_eq!(step.records[0].message, "last");
    }
}
