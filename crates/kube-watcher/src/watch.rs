use super::*;
use anyhow::{anyhow, bail, Context};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

const DELETED_RETENTION_MS: i64 = 15 * 24 * 3600 * 1000;
const MAX_DELETED: usize = 10_000;

#[derive(Debug)]
struct Expired;

impl std::fmt::Display for Expired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Kubernetes resource version expired")
    }
}
impl std::error::Error for Expired {}

fn classify(e: kube::Error) -> anyhow::Error {
    if let kube::Error::Api(ref api) = e {
        if api.code == 410 || api.reason == "Expired" || api.reason == "Gone" {
            return Expired.into();
        }
    }
    e.into()
}

fn encode(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

async fn list(client: &kube::Client, path: &str) -> Result<(Vec<Value>, String)> {
    let mut out = Vec::new();
    let mut continuation = String::new();
    let mut version = String::new();
    loop {
        let mut uri = format!("{path}?limit=500");
        if !continuation.is_empty() {
            uri.push_str(&format!("&continue={}", encode(&continuation)));
        }
        let req = http::Request::builder().uri(uri).body(Vec::new())?;
        let page: Value = tokio::time::timeout(Duration::from_secs(30), client.request(req))
            .await
            .context("Kubernetes list timed out")?
            .map_err(classify)?;
        let items = page
            .get("items")
            .and_then(Value::as_array)
            .context("Kubernetes list response has no items")?;
        out.extend(items.iter().cloned());
        let rv = s(&page, "/metadata/resourceVersion");
        if !rv.is_empty() {
            version = rv.to_string();
        }
        continuation = s(&page, "/metadata/continue").to_string();
        if continuation.is_empty() {
            break;
        }
    }
    if version.is_empty() {
        bail!("Kubernetes list response has no resourceVersion");
    }
    Ok((out, version))
}

pub(super) struct State {
    cluster: String,
    metadata: Arc<Metadata>,
    current: BTreeMap<String, ResourceRecord>,
    health: BTreeMap<String, Health>,
}

#[derive(Clone, PartialEq)]
enum Health {
    Starting,
    Connected,
    Failed(String),
}

impl State {
    pub(super) fn new(cluster: String, metadata: Arc<Metadata>) -> Result<Self> {
        let current = metadata
            .list::<ResourceRecord>("resources")?
            .into_iter()
            .filter(|(_, r)| r.resource.cluster_id == cluster)
            .collect();
        let mut health = BTreeMap::new();
        for (kind, _) in KINDS {
            health.insert((*kind).to_string(), Health::Starting);
        }
        health.insert("Event".into(), Health::Starting);
        Ok(Self {
            cluster,
            metadata,
            current,
            health,
        })
    }

    fn owner(&self, namespace: &str, replicaset: &str) -> Option<(String, String)> {
        self.current.values().find_map(|r| {
            if r.kind == "ReplicaSet" && r.resource.namespace == namespace && r.name == replicaset {
                let kind = s(&r.details, "/owner/kind");
                let name = s(&r.details, "/owner/name");
                if !kind.is_empty() {
                    return Some((kind.to_string(), name.to_string()));
                }
            }
            None
        })
    }

    fn resolve(&self, r: &mut ResourceRecord) {
        if r.kind == "Pod" {
            let rs = s(&r.details, "/replicaset").to_string();
            let rs = if rs.is_empty() && r.resource.workload_kind == "ReplicaSet" {
                r.resource.workload_name.clone()
            } else {
                rs
            };
            if !rs.is_empty() {
                if let Some((kind, name)) = self.owner(&r.resource.namespace, &rs) {
                    r.resource.workload_kind = kind;
                    r.resource.workload_name = name;
                }
            }
        }
    }

    fn record(&self, kind: &str, v: &Value) -> Result<(String, ResourceRecord)> {
        let mut r = convert(kind, v, &self.cluster);
        // Pertisk KOS can omit UIDs from built-in namespaces.
        if r.uid.is_empty() && kind == "Namespace" && !r.name.is_empty() {
            r.uid = format!(
                "namespace:{}:{}",
                r.name,
                s(v, "/metadata/creationTimestamp")
            );
        }
        if r.uid.is_empty() {
            bail!("Kubernetes {kind} object has no UID");
        }
        if kind == "ReplicaSet" {
            if let Some(owner) = v.pointer("/metadata/ownerReferences/0") {
                r.details["owner"] = json!({
                    "kind": s(owner, "/kind"),
                    "name": s(owner, "/name"),
                });
            }
        }
        if kind == "Pod" && r.resource.workload_kind == "ReplicaSet" {
            r.details["replicaset"] = json!(r.resource.workload_name);
        }
        self.resolve(&mut r);
        Ok((format!("{kind}/{}", r.uid), r))
    }

    fn save(&mut self, key: String, r: ResourceRecord) -> Result<()> {
        if self.current.get(&key) != Some(&r) {
            self.metadata.put("resources", &key, &r)?;
            self.current.insert(key, r);
        }
        Ok(())
    }

    fn remove(&mut self, key: &str, deleted: Option<ResourceRecord>) -> Result<()> {
        let existing = self.current.get(key).cloned();
        if let Some(mut r) = deleted.or_else(|| existing.clone()) {
            if r.kind == "Pod" {
                if let Some(old) = &existing {
                    // Preserve workload resolution if the owning ReplicaSet is already gone.
                    if r.resource.workload_kind == "ReplicaSet"
                        && old.resource.workload_kind != "ReplicaSet"
                    {
                        r.resource.workload_kind = old.resource.workload_kind.clone();
                        r.resource.workload_name = old.resource.workload_name.clone();
                    }
                }
                let already = existing.is_none()
                    && self
                        .metadata
                        .get::<ResourceRecord>("deleted_resources", key)?
                        .is_some();
                if !already {
                    let last_status = r.status.clone();
                    if !r.details.is_object() {
                        r.details = json!({});
                    }
                    r.details["deleted_at"] = json!(now_ms());
                    r.details["last_status"] = json!(last_status);
                    r.status = "Deleted".into();
                    // Persist history first so a crash cannot lose deleted pod metadata.
                    self.metadata.put("deleted_resources", key, &r)?;
                }
            }
        }
        if existing.is_some() {
            self.metadata.delete("resources", key)?;
            self.current.remove(key);
        }
        Ok(())
    }

    fn prune_deleted(&self) -> Result<()> {
        let mut deleted = self.metadata.list::<ResourceRecord>("deleted_resources")?;
        deleted.retain(|(_, r)| r.resource.cluster_id == self.cluster);
        deleted
            .sort_by_key(|(_, r)| std::cmp::Reverse(r.details["deleted_at"].as_i64().unwrap_or(0)));
        let cutoff = now_ms() - DELETED_RETENTION_MS;
        for (i, (key, r)) in deleted.into_iter().enumerate() {
            if i >= MAX_DELETED || r.details["deleted_at"].as_i64().unwrap_or(0) < cutoff {
                self.metadata.delete("deleted_resources", &key)?;
            }
        }
        Ok(())
    }

    fn refresh_pods(&mut self) -> Result<()> {
        let mut changed = Vec::new();
        for (key, r) in &self.current {
            if r.kind == "Pod" {
                let mut updated = r.clone();
                self.resolve(&mut updated);
                if &updated != r {
                    changed.push((key.clone(), updated));
                }
            }
        }
        for (key, r) in changed {
            self.save(key, r)?;
        }
        Ok(())
    }

    pub(super) fn reconcile(&mut self, kind: &str, items: &[Value]) -> Result<()> {
        let mut incoming = BTreeMap::new();
        for item in items {
            let (key, r) = self.record(kind, item)?;
            incoming.insert(key, r);
        }
        let removed: Vec<String> = self
            .current
            .iter()
            .filter(|(key, r)| r.kind == kind && !incoming.contains_key(*key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in &removed {
            self.remove(key, None)?;
        }
        for (key, r) in incoming {
            self.save(key, r)?;
        }
        if kind == "ReplicaSet" {
            self.refresh_pods()?;
        }
        if kind == "Pod" {
            self.prune_deleted()?;
        }
        Ok(())
    }

    pub(super) fn apply(&mut self, kind: &str, action: &str, object: &Value) -> Result<()> {
        match action {
            "ADDED" | "MODIFIED" => {
                let (key, r) = self.record(kind, object)?;
                self.save(key, r)?;
                if kind == "ReplicaSet" {
                    self.refresh_pods()?;
                }
                Ok(())
            }
            "DELETED" => {
                let (key, r) = self.record(kind, object)?;
                self.remove(&key, Some(r))?;
                if kind == "Pod" {
                    self.prune_deleted()?;
                }
                Ok(())
            }
            "BOOKMARK" => Ok(()),
            _ => bail!("unknown Kubernetes watch event type {action}"),
        }
    }

    fn set_health(&mut self, kind: &str, health: Health) {
        if self.health.get(kind) == Some(&health) {
            return;
        }
        self.health.insert(kind.to_string(), health);
        let errors: Vec<String> = self
            .health
            .iter()
            .filter_map(|(k, h)| match h {
                Health::Failed(e) => Some(format!("{k}: {e}")),
                _ => None,
            })
            .collect();
        let connected = self.health.values().all(|h| *h == Health::Connected);
        let mut status = json!({
            "connected": connected,
            "updated": now_ms(),
            "resources": self.current.len(),
        });
        if !errors.is_empty() {
            status["error"] = json!(errors.join("; "));
        }
        if let Err(e) = self.metadata.put("system", "kubernetes", &status) {
            tracing::warn!("Cannot store Kubernetes watcher status: {e:#}");
        }
    }
}

pub(super) type Shared = Arc<Mutex<State>>;

fn with_state<T>(shared: &Shared, f: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
    let mut guard = shared
        .lock()
        .map_err(|_| anyhow!("Kubernetes watcher state lock poisoned"))?;
    f(&mut guard)
}

#[derive(Default)]
struct SeenEvents {
    ids: BTreeSet<String>,
    order: std::collections::VecDeque<String>,
}

impl SeenEvents {
    fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    fn insert(&mut self, id: String) {
        if self.ids.insert(id.clone()) {
            self.order.push_back(id);
        }
        while self.order.len() > 20_000 {
            if let Some(old) = self.order.pop_front() {
                self.ids.remove(&old);
            }
        }
    }
}

async fn store_events(
    shared: &Shared,
    storage: &dyn TelemetryStore,
    seen: &mut SeenEvents,
    items: &[Value],
) -> Result<()> {
    let cluster = with_state(shared, |s| Ok(s.cluster.clone()))?;
    let mut batch_ids = BTreeSet::new();
    let pending: Vec<EventRecord> = items
        .iter()
        .map(|v| convert_event(v, &cluster))
        .filter(|e| !seen.contains(&e.record_id) && batch_ids.insert(e.record_id.clone()))
        .collect();
    for chunk in pending.chunks(200) {
        storage
            .write(&Batch {
                events: chunk.to_vec(),
                ..Default::default()
            })
            .await?;
        for e in chunk {
            seen.insert(e.record_id.clone());
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct Timing {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
        }
    }
}

pub(super) async fn watch_kind(
    client: kube::Client,
    kind: &'static str,
    path: &'static str,
    shared: Shared,
    storage: Arc<dyn TelemetryStore>,
    timing: Timing,
) {
    let mut version: Option<String> = None;
    let mut seen = SeenEvents::default();
    let mut backoff = timing.initial_backoff;

    loop {
        let result: Result<()> = async {
            if version.is_none() {
                let (items, rv) = list(&client, path).await?;
                if kind == "Event" {
                    store_events(&shared, storage.as_ref(), &mut seen, &items).await?;
                } else {
                    with_state(&shared, |s| s.reconcile(kind, &items))?;
                }
                version = Some(rv);
            }
            let rv = version.clone().unwrap_or_default();
            let uri = format!(
                "{path}?watch=true&allowWatchBookmarks=true&timeoutSeconds=300&resourceVersion={}",
                encode(&rv)
            );
            let req = http::Request::builder().uri(uri).body(Vec::new())?;
            let stream = tokio::time::timeout(Duration::from_secs(30), client.request_stream(req))
                .await
                .context("Kubernetes watch connection timed out")?
                .map_err(classify)?;
            let mut stream = std::pin::pin!(stream);
            with_state(&shared, |s| {
                s.set_health(kind, Health::Connected);
                Ok(())
            })?;

            loop {
                let mut buffer = Vec::new();
                let read = tokio::time::timeout(
                    Duration::from_secs(330),
                    pertisk_common::transport::read_stream_line(stream.as_mut(), &mut buffer),
                )
                .await
                .context("Kubernetes watch stopped responding")??;
                if !read {
                    return Ok(());
                }
                if buffer.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let event: Value =
                    serde_json::from_slice(&buffer).context("invalid Kubernetes watch event")?;
                let action = s(&event, "/type");
                let object = &event["object"];
                if action == "ERROR" {
                    let code = object["code"].as_u64().unwrap_or(0);
                    if code == 410 || s(object, "/reason") == "Expired" {
                        return Err(Expired.into());
                    }
                    bail!("Kubernetes watch error {code}: {}", s(object, "/message"));
                }
                if kind == "Event" {
                    match action {
                        "ADDED" | "MODIFIED" => {
                            store_events(
                                &shared,
                                storage.as_ref(),
                                &mut seen,
                                std::slice::from_ref(object),
                            )
                            .await?;
                        }
                        "DELETED" | "BOOKMARK" => {}
                        _ => bail!("unknown Kubernetes watch event type {action}"),
                    }
                } else {
                    with_state(&shared, |s| s.apply(kind, action, object))?;
                }
                let next = s(object, "/metadata/resourceVersion");
                if !next.is_empty() {
                    version = Some(next.to_string());
                }
                backoff = timing.initial_backoff;
            }
        }
        .await;

        match result {
            Ok(()) => {
                // The API server periodically closes watches. Resume from the last version.
                tokio::time::sleep(timing.initial_backoff.min(Duration::from_millis(100))).await;
            }
            Err(e) if e.downcast_ref::<Expired>().is_some() => {
                tracing::info!("Kubernetes {kind} watch expired; listing resources again");
                version = None;
                tokio::time::sleep(timing.initial_backoff.min(Duration::from_millis(100))).await;
            }
            Err(e) => {
                tracing::warn!("Kubernetes {kind} watch failed: {e:#}");
                let _ = with_state(&shared, |s| {
                    s.set_health(kind, Health::Failed(e.to_string()));
                    Ok(())
                });
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(timing.max_backoff);
            }
        }
    }
}

pub(super) fn start(
    client: kube::Client,
    shared: Shared,
    storage: Arc<dyn TelemetryStore>,
    timing: Timing,
) -> tokio::task::JoinSet<()> {
    let mut tasks = tokio::task::JoinSet::new();
    for &(kind, path) in KINDS.iter().chain([("Event", "/api/v1/events")].iter()) {
        tasks.spawn(watch_kind(
            client.clone(),
            kind,
            path,
            shared.clone(),
            storage.clone(),
            timing,
        ));
    }
    tasks
}
