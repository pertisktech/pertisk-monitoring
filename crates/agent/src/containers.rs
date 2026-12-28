use pertisk_common::Resource;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Default, Clone)]
pub struct Mapping {
    containers: BTreeMap<String, Resource>,
    pods: BTreeMap<String, Resource>,
    host_network: BTreeSet<String>,
}

fn normalize(s: &str) -> String {
    s.replace('_', "-")
}

impl Mapping {
    pub fn new(pods: &[Value], node: &str, cluster: &str) -> Self {
        let mut m = Self::default();
        for p in pods {
            let r = crate::pod_resource(p, node, cluster);
            if r.pod_uid.is_empty() {
                continue;
            }
            m.pods.insert(normalize(&r.pod_uid), r.clone());
            if p["spec"]["hostNetwork"].as_bool() == Some(true) {
                m.host_network.insert(r.pod_uid.clone());
            }
            for field in [
                "containerStatuses",
                "initContainerStatuses",
                "ephemeralContainerStatuses",
            ] {
                if let Some(items) = p["status"][field].as_array() {
                    for c in items {
                        let (Some(id), Some(name)) =
                            (c["containerID"].as_str(), c["name"].as_str())
                        else {
                            continue;
                        };
                        let id = id.rsplit("://").next().unwrap_or(id);
                        if !id.is_empty() {
                            let mut cr = r.clone();
                            cr.container = name.into();
                            m.containers.insert(id.to_string(), cr);
                        }
                    }
                }
            }
        }
        m
    }

    pub fn resolve(&self, path: &Path, base: &Resource) -> Resource {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let id = container_id(&name);
        if let Some(r) = self.containers.get(&id) {
            return r.clone();
        }
        for component in path.components().rev() {
            let c = component.as_os_str().to_string_lossy();
            let c = normalize(&c);
            if let Some(pos) = c.rfind("pod") {
                // systemd names contain prefixes such as kubepods-burstable-pod<uid>.
                for (idx, _) in c.match_indices("pod") {
                    let _ = pos;
                    let candidate = c[idx + 3..].trim_end_matches(".slice");
                    if let Some(r) = self.pods.get(candidate) {
                        let mut r = r.clone();
                        r.container = id;
                        return r;
                    }
                }
            }
        }
        let mut r = base.clone();
        r.container = name.to_string();
        r
    }

    pub fn uses_host_network(&self, r: &Resource) -> bool {
        self.host_network.contains(&r.pod_uid)
    }
}

pub fn container_id(name: &str) -> String {
    let n = name.strip_suffix(".scope").unwrap_or(name);
    for prefix in ["cri-containerd-", "crio-", "docker-", "containerd-"] {
        if let Some(id) = n.strip_prefix(prefix) {
            return id.to_string();
        }
    }
    n.to_string()
}

fn is_container(path: &Path, mapping: Option<&Mapping>) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let id = container_id(&name);
    if mapping
        .map(|m| m.containers.contains_key(&id))
        .unwrap_or(false)
    {
        return true;
    }
    if name.starts_with("cri-containerd-")
        || name.starts_with("crio-")
        || name.starts_with("docker-")
        || name.starts_with("containerd-")
    {
        return true;
    }
    // cgroupfs driver: kubepods/[qos/]pod<uid>/<64-character container id>
    id.len() == 64
        && id.bytes().all(|b| b.is_ascii_hexdigit())
        && path
            .parent()
            .and_then(Path::file_name)
            .map(|p| p.to_string_lossy().starts_with("pod"))
            .unwrap_or(false)
}

pub fn find(root: &Path, mapping: &Mapping) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(root, root, 0, mapping, &mut out);
    out
}

fn walk(root: &Path, path: &Path, depth: usize, mapping: &Mapping, out: &mut Vec<PathBuf>) {
    if depth > 8 || out.len() >= 5000 {
        return;
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(path)
        .map(|e| {
            e.flatten()
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();
    for p in dirs {
        if out.len() >= 5000 {
            break;
        }
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let root_is_kubepods = root
            .file_name()
            .map(|n| n.to_string_lossy().starts_with("kubepods"))
            .unwrap_or(false);
        if is_container(&p, Some(mapping))
            && (p.join("memory.current").exists() || p.join("cpu.stat").exists())
        {
            out.push(p);
        } else if depth == 0 && !root_is_kubepods && !name.starts_with("kubepods") {
            continue;
        } else {
            walk(root, &p, depth + 1, mapping, out);
        }
    }
}

/// Find one readable network statistics file per pod.
pub fn pod_networks(
    proc_root: &Path,
    cgroup_root: &Path,
    cgroups: &[(PathBuf, Resource)],
) -> BTreeMap<String, (Resource, String)> {
    let mut by_path: BTreeMap<PathBuf, &Resource> = BTreeMap::new();
    for (p, r) in cgroups {
        if !r.pod_uid.is_empty() {
            if let Ok(rel) = p.strip_prefix(cgroup_root) {
                by_path.insert(rel.to_path_buf(), r);
            }
        }
    }
    let mut out = BTreeMap::new();
    if by_path.is_empty() {
        return out;
    }

    // cgroup.procs is the most direct source when the host cgroup tree is mounted.
    for (path, resource) in cgroups {
        if resource.pod_uid.is_empty() || out.contains_key(&resource.pod_uid) {
            continue;
        }
        let procs = std::fs::read_to_string(path.join("cgroup.procs")).unwrap_or_default();
        for pid in procs.lines().take(16) {
            if let Ok(net) = std::fs::read_to_string(proc_root.join(pid.trim()).join("net/dev")) {
                let mut r = resource.clone();
                r.container.clear();
                out.insert(r.pod_uid.clone(), (r, net));
                break;
            }
        }
    }

    if out.len()
        < by_path
            .values()
            .map(|r| &r.pod_uid)
            .collect::<BTreeSet<_>>()
            .len()
    {
        if let Ok(entries) = std::fs::read_dir(proc_root) {
            for e in entries.flatten() {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if !name.bytes().all(|b| b.is_ascii_digit()) || name.is_empty() {
                    continue;
                }
                let content = std::fs::read_to_string(e.path().join("cgroup")).unwrap_or_default();
                for line in content.lines() {
                    if let Some(cg) = line.strip_prefix("0::") {
                        let rel = Path::new(cg.trim_start_matches('/'));
                        let found = by_path.get(rel).copied().or_else(|| {
                            by_path
                                .iter()
                                .find(|(p, _)| rel.ends_with(p))
                                .map(|(_, r)| *r)
                        });
                        if let Some(r) = found {
                            if !out.contains_key(&r.pod_uid) {
                                if let Ok(net) = std::fs::read_to_string(e.path().join("net/dev")) {
                                    let mut r = r.clone();
                                    r.container.clear();
                                    out.insert(r.pod_uid.clone(), (r, net));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub fn inodes(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn statvfs(path: *const std::ffi::c_char, buf: *mut std::ffi::c_void) -> std::ffi::c_int;
    }
    let p = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // Linux 64-bit statvfs consists of 64-bit fields followed by reserved space.
    let mut buf = [0u64; 32];
    // SAFETY: p is NUL-terminated and buf is larger than the Linux statvfs structure.
    let rc = unsafe { statvfs(p.as_ptr(), buf.as_mut_ptr().cast()) };
    if rc == 0 {
        Some((buf[5], buf[6]))
    } else {
        None
    }
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
pub fn inodes(_path: &Path) -> Option<(u64, u64)> {
    None
}
