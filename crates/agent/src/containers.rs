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
    runtime_pods: Vec<Resource>,
    runtime_processes: BTreeMap<String, Vec<String>>,
    own_processes: Vec<(String, String)>,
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
            let mut runtime = r.clone();
            if let Some(containers) = p["spec"]["containers"].as_array() {
                if containers.len() == 1 {
                    runtime.container = containers[0]["name"].as_str().unwrap_or("").into();
                }
            }
            m.runtime_pods.push(runtime);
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
            {
                // systemd names contain prefixes such as kubepods-burstable-pod<uid>.
                for (idx, _) in c.match_indices("pod") {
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

    /// Some runtimes report PID 0 in cgroup.procs for processes outside the
    /// agent's PID namespace. Find those processes through the host /proc mount.
    pub fn index_processes(&mut self, proc_root: &Path) {
        self.runtime_processes.clear();
        self.own_processes.clear();
        let own_namespace = std::fs::read_link("/proc/self/ns/mnt").ok();
        if let Ok(entries) = std::fs::read_dir(proc_root) {
            for e in entries.flatten() {
                let pid = e.file_name().to_string_lossy().to_string();
                if pid.is_empty() || pid == "0" || !pid.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let content = std::fs::read_to_string(e.path().join("cgroup")).unwrap_or_default();
                if content.trim() == "0::/"
                    && own_namespace.is_some()
                    && std::fs::read_link(e.path().join("ns/mnt")).ok() == own_namespace
                {
                    let status =
                        std::fs::read_to_string(e.path().join("status")).unwrap_or_default();
                    if let Some(local) = status
                        .lines()
                        .find_map(|l| l.strip_prefix("NSpid:"))
                        .and_then(|l| l.split_whitespace().last())
                    {
                        self.own_processes.push((local.to_string(), pid.clone()));
                    }
                }
                for line in content.lines() {
                    if let Some(cg) = line.strip_prefix("0::") {
                        let id = cg.rsplit('/').next().unwrap_or("");
                        if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                            self.runtime_processes
                                .entry(id.to_string())
                                .or_default()
                                .push(pid.clone());
                        }
                    }
                }
            }
        }
        for pids in self.runtime_processes.values_mut() {
            pids.sort_by_key(|p| p.parse::<u32>().unwrap_or(u32::MAX));
        }
    }

    fn runtime_pids(&self, path: &Path) -> Vec<String> {
        // Prefer host PIDs: cgroup.procs can contain PIDs from another namespace.
        let id = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some(found) = self.runtime_processes.get(id.as_ref()) {
            if !found.is_empty() {
                return found.clone();
            }
        }
        let procs = std::fs::read_to_string(path.join("cgroup.procs")).unwrap_or_default();
        let pids: Vec<String> = procs
            .lines()
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != "0" && p.bytes().all(|b| b.is_ascii_digit()))
            .map(str::to_string)
            .collect();
        let own: Vec<String> = self
            .own_processes
            .iter()
            .filter(|(local, _)| pids.contains(local))
            .map(|(_, host)| host.clone())
            .collect();
        if !own.is_empty() {
            return own;
        }
        pids
    }

    pub fn is_pause_container(&self, path: &Path, proc_root: &Path) -> bool {
        if !is_pertisk_container(path) {
            return false;
        }
        let pids = self.runtime_pids(path);
        if pids.len() != 1 {
            return false;
        }
        std::fs::read(proc_root.join(&pids[0]).join("cmdline"))
            .map(|cmd| cmd == b"/pause\0" || cmd == b"/pause")
            .unwrap_or(false)
    }

    /// Pertisk KOS omits container IDs from pod status. Identify those pods
    /// using the runtime mounts visible through the host process filesystem.
    pub fn resolve_with_proc(&self, path: &Path, base: &Resource, proc_root: &Path) -> Resource {
        let resolved = self.resolve(path, base);
        if !resolved.pod_uid.is_empty() || !is_pertisk_container(path) {
            return resolved;
        }
        let procs = self.runtime_pids(path);
        for pid in procs.iter().take(16) {
            let pid = pid.trim();
            if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let process = proc_root.join(pid);
            let mounts = std::fs::read_to_string(process.join("mountinfo")).unwrap_or_default();
            let mut matches = BTreeSet::new();
            for line in mounts.lines() {
                let Some(root) = line.split_whitespace().nth(3) else {
                    continue;
                };
                let Some(rest) = root.strip_prefix("/pertisk-cri/") else {
                    continue;
                };
                let key = rest.split('/').next().unwrap_or("");
                for (i, r) in self.runtime_pods.iter().enumerate() {
                    if key == format!("{}-{}", r.namespace, r.pod) {
                        matches.insert(i);
                    }
                }
            }
            if matches.is_empty() {
                let hostname =
                    std::fs::read_to_string(process.join("root/etc/hostname")).unwrap_or_default();
                let hostname = hostname.trim();
                if !hostname.is_empty() {
                    for (i, r) in self.runtime_pods.iter().enumerate() {
                        if !self.host_network.contains(&r.pod_uid) && r.pod == hostname {
                            matches.insert(i);
                        }
                    }
                }
            }
            if matches.len() == 1 {
                let mut r = self.runtime_pods[*matches.iter().next().unwrap()].clone();
                if r.container.is_empty() {
                    r.container = resolved.container.clone();
                }
                return r;
            }
        }
        resolved
    }
}

fn is_pertisk_container(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|p| p == "k8s.io")
        && name.len() == 64
        && name.bytes().all(|b| b.is_ascii_hexdigit())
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
    if is_pertisk_container(path) {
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
        } else if depth == 0 && !root_is_kubepods && (name == "kubelet.slice" || name == "kubelet")
        {
            if let Ok(children) = std::fs::read_dir(&p) {
                let mut children: Vec<_> = children
                    .flatten()
                    .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                    .filter(|e| {
                        let n = e.file_name();
                        let n = n.to_string_lossy();
                        n.starts_with("kubelet-kubepods") || n.starts_with("kubepods")
                    })
                    .map(|e| e.path())
                    .collect();
                children.sort();
                for child in children {
                    walk(root, &child, depth + 2, mapping, out);
                }
            }
        } else if depth == 0
            && !root_is_kubepods
            && !name.starts_with("kubepods")
            && name != "k8s.io"
        {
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
        // Pertisk KOS reports namespace-local PIDs here; use host /proc below.
        if is_pertisk_container(path) {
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
                                .find(|(p, _)| {
                                    rel.ends_with(p)
                                        || (p.parent() == Some(Path::new("k8s.io"))
                                            && cg.strip_prefix("/../").is_some_and(|id| {
                                                p.file_name().is_some_and(|n| n == id)
                                            }))
                                })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_containers_under_kubelet_slice() {
        let root = std::env::temp_dir().join(format!("pertisk-kubelet-{}", uuid::Uuid::new_v4()));
        let container = root
            .join("kubelet.slice/kubelet-kubepods.slice/kubelet-kubepods-burstable.slice")
            .join("kubelet-kubepods-burstable-podabc_def.slice")
            .join(format!("cri-containerd-{}.scope", "a".repeat(64)));
        std::fs::create_dir_all(&container).unwrap();
        std::fs::write(container.join("memory.current"), "100").unwrap();
        let unrelated = root
            .join("system.slice")
            .join(format!("docker-{}.scope", "b".repeat(64)));
        std::fs::create_dir_all(&unrelated).unwrap();
        std::fs::write(unrelated.join("memory.current"), "100").unwrap();

        let mapping = Mapping::new(
            &[serde_json::json!({"metadata":{"name":"web","namespace":"default","uid":"abc-def"}})],
            "node",
            "cluster",
        );
        let found = find(&root, &mapping);
        assert_eq!(found, vec![container.clone()]);
        assert_eq!(mapping.resolve(&container, &Resource::default()).pod, "web");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn maps_pertisk_cgroups_without_container_ids() {
        let root = std::env::temp_dir().join(format!("pertisk-kos-{}", uuid::Uuid::new_v4()));
        let cg = root.join("cg");
        let proc = root.join("proc");
        let container = cg.join("k8s.io").join("a".repeat(64));
        let pause = cg.join("k8s.io").join("b".repeat(64));
        std::fs::create_dir_all(&container).unwrap();
        std::fs::create_dir_all(&pause).unwrap();
        std::fs::create_dir_all(proc.join("10")).unwrap();
        std::fs::create_dir_all(proc.join("11")).unwrap();
        std::fs::write(container.join("memory.current"), "100").unwrap();
        std::fs::write(container.join("cgroup.procs"), "10\n").unwrap();
        std::fs::write(pause.join("memory.current"), "10").unwrap();
        std::fs::write(pause.join("cgroup.procs"), "11\n").unwrap();
        std::fs::write(proc.join("11/cmdline"), b"/pause\0").unwrap();
        std::fs::write(
            proc.join("10/mountinfo"),
            "285 277 0:38 /pertisk-cri/default-web/volumes/app /app ro - tmpfs tmpfs rw\n",
        )
        .unwrap();
        let mapping = Mapping::new(
            &[serde_json::json!({
                "metadata":{"name":"web","namespace":"default","uid":"abc"},
                "spec":{"containers":[{"name":"server"}]}
            })],
            "node",
            "cluster",
        );
        assert_eq!(find(&cg, &mapping).len(), 2);
        let r = mapping.resolve_with_proc(&container, &Resource::default(), &proc);
        assert_eq!(r.pod, "web");
        assert_eq!(r.namespace, "default");
        assert_eq!(r.container, "server");
        assert!(mapping.is_pause_container(&pause, &proc));
        assert!(!mapping.is_pause_container(&container, &proc));

        // The runtime reports zero for PIDs outside the agent's namespace.
        std::fs::write(container.join("cgroup.procs"), "0\n").unwrap();
        std::fs::write(pause.join("cgroup.procs"), "0\n").unwrap();
        std::fs::write(
            proc.join("10/cgroup"),
            format!("0::/../{}\n", "a".repeat(64)),
        )
        .unwrap();
        std::fs::write(
            proc.join("11/cgroup"),
            format!("0::/../{}\n", "b".repeat(64)),
        )
        .unwrap();
        let mut mapping = mapping;
        mapping.index_processes(&proc);
        let r = mapping.resolve_with_proc(&container, &Resource::default(), &proc);
        assert_eq!(r.pod, "web");
        assert!(mapping.is_pause_container(&pause, &proc));
        std::fs::create_dir_all(proc.join("10/net")).unwrap();
        std::fs::write(proc.join("10/net/dev"), "network").unwrap();
        let networks = pod_networks(&proc, &cg, &[(container, r)]);
        assert_eq!(networks["abc"].1, "network");
        std::fs::remove_dir_all(root).unwrap();
    }
}
