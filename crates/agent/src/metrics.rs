use pertisk_common::*;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Instant,
};

pub struct Collector {
    proc_root: PathBuf,
    sys_root: PathBuf,
    cgroup_root: PathBuf,
    resource: Resource,
    previous_cpu: BTreeMap<String, (u64, u64)>,
    previous_counters: BTreeMap<String, (f64, Instant)>,
    system: sysinfo::System,
    mapping: crate::containers::Mapping,
    previous_disk: BTreeMap<String, (f64, f64)>,
}

impl Collector {
    pub fn new(proc_root: &str, sys_root: &str, cgroup_root: &str, resource: Resource) -> Self {
        Self {
            proc_root: proc_root.into(),
            sys_root: sys_root.into(),
            cgroup_root: cgroup_root.into(),
            resource,
            previous_cpu: BTreeMap::new(),
            previous_counters: BTreeMap::new(),
            system: sysinfo::System::new_all(),
            mapping: crate::containers::Mapping::default(),
            previous_disk: BTreeMap::new(),
        }
    }

    pub fn set_pods(&mut self, pods: &[serde_json::Value]) {
        self.mapping =
            crate::containers::Mapping::new(pods, &self.resource.node, &self.resource.cluster_id);
    }

    fn push(
        &self,
        out: &mut Vec<MetricRecord>,
        name: &str,
        value: f64,
        labels: &[(&str, &str)],
        resource: Option<Resource>,
    ) {
        if !value.is_finite() {
            return;
        }
        out.push(MetricRecord {
            timestamp: now_ms(),
            record_id: uuid::Uuid::new_v4().to_string(),
            resource: resource.unwrap_or_else(|| self.resource.clone()),
            name: name.into(),
            metric_type: MetricType::Gauge,
            value,
            labels: labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        });
    }

    fn rate(&mut self, key: String, value: f64) -> Option<f64> {
        let now = Instant::now();
        let previous = self.previous_counters.insert(key, (value, now));
        previous.and_then(|(old, time)| {
            let dt = now.duration_since(time).as_secs_f64();
            if dt > 0.0 && value >= old {
                Some((value - old) / dt)
            } else {
                None
            }
        })
    }

    pub fn collect(&mut self) -> Vec<MetricRecord> {
        let mut out = Vec::new();
        if self.proc_root.join("stat").exists() {
            self.linux(&mut out);
        } else {
            self.generic(&mut out);
        }
        for (sensor, metric) in [
            ("temperature", "node_temperature_celsius"),
            ("fan", "node_fan_rpm"),
            ("power", "node_power_watts"),
        ] {
            let available = out.iter().any(|m| m.name == metric);
            self.push(
                &mut out,
                "node_sensor_available",
                if available { 1.0 } else { 0.0 },
                &[("sensor", sensor)],
                None,
            );
        }
        let cgroups = self.cgroup_root.join("cgroup.controllers").exists()
            || out.iter().any(|m| m.name.starts_with("container_"));
        self.push(
            &mut out,
            "node_sensor_available",
            if cgroups { 1.0 } else { 0.0 },
            &[("sensor", "cgroup_v2")],
            None,
        );
        // Discard rate state for devices and containers that no longer exist.
        let now = Instant::now();
        self.previous_counters
            .retain(|_, (_, t)| now.duration_since(*t).as_secs() < 3600);
        out
    }

    fn generic(&mut self, out: &mut Vec<MetricRecord>) {
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.push(
            out,
            "node_cpu_usage_percent",
            self.system.global_cpu_usage() as f64,
            &[],
            None,
        );
        let cpus: Vec<_> = self
            .system
            .cpus()
            .iter()
            .map(|c| c.cpu_usage() as f64)
            .collect();
        for (i, cpu) in cpus.into_iter().enumerate() {
            self.push(
                out,
                "node_cpu_core_usage_percent",
                cpu,
                &[("cpu", &i.to_string())],
                None,
            );
        }
        let total = self.system.total_memory() as f64;
        let used = self.system.used_memory() as f64;
        self.memory(out, total, used);
        let disks = sysinfo::Disks::new_with_refreshed_list();
        for d in disks.list() {
            let mount = d.mount_point().to_string_lossy().to_string();
            self.push(
                out,
                "node_disk_total_bytes",
                d.total_space() as f64,
                &[("mount", &mount)],
                None,
            );
            self.push(
                out,
                "node_disk_used_bytes",
                d.total_space().saturating_sub(d.available_space()) as f64,
                &[("mount", &mount)],
                None,
            );
        }
        let networks = sysinfo::Networks::new_with_refreshed_list();
        for (name, n) in &networks {
            if let Some(v) = self.rate(format!("rx:{name}"), n.total_received() as f64) {
                self.push(
                    out,
                    "node_network_receive_bytes_per_second",
                    v,
                    &[("interface", name)],
                    None,
                );
            }
            if let Some(v) = self.rate(format!("tx:{name}"), n.total_transmitted() as f64) {
                self.push(
                    out,
                    "node_network_transmit_bytes_per_second",
                    v,
                    &[("interface", name)],
                    None,
                );
            }
        }
    }

    fn memory(&self, out: &mut Vec<MetricRecord>, total: f64, used: f64) {
        self.push(out, "node_memory_total_bytes", total, &[], None);
        self.push(out, "node_memory_used_bytes", used, &[], None);
        if total > 0.0 {
            self.push(
                out,
                "node_memory_usage_percent",
                used / total * 100.0,
                &[],
                None,
            );
        }
    }

    fn linux(&mut self, out: &mut Vec<MetricRecord>) {
        let stat = read(self.proc_root.join("stat"));
        for line in stat.lines() {
            let mut fields = line.split_whitespace();
            let Some(cpu) = fields.next() else { continue };
            if !cpu.starts_with("cpu") {
                continue;
            }
            let values: Vec<u64> = fields.take(8).filter_map(|v| v.parse().ok()).collect();
            if values.len() < 4 {
                continue;
            }
            let total: u64 = values.iter().sum();
            let idle = values[3] + values.get(4).copied().unwrap_or(0);
            if let Some((pt, pi)) = self.previous_cpu.insert(cpu.into(), (total, idle)) {
                let dt = total.saturating_sub(pt);
                if dt > 0 {
                    let usage = 100.0 * (1.0 - idle.saturating_sub(pi) as f64 / dt as f64);
                    if cpu == "cpu" {
                        self.push(
                            out,
                            "node_cpu_usage_percent",
                            usage.clamp(0.0, 100.0),
                            &[],
                            None,
                        );
                    } else {
                        self.push(
                            out,
                            "node_cpu_core_usage_percent",
                            usage.clamp(0.0, 100.0),
                            &[("cpu", cpu.trim_start_matches("cpu"))],
                            None,
                        );
                    }
                }
            }
        }

        let mem: BTreeMap<String, f64> = read(self.proc_root.join("meminfo"))
            .lines()
            .filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                Some((
                    k.into(),
                    v.split_whitespace().next()?.parse::<f64>().ok()? * 1024.0,
                ))
            })
            .collect();
        let total = *mem.get("MemTotal").unwrap_or(&0.0);
        let available = *mem.get("MemAvailable").unwrap_or(&0.0);
        self.memory(out, total, (total - available).max(0.0));
        if let (Some(total), Some(free)) = (mem.get("SwapTotal"), mem.get("SwapFree")) {
            self.push(out, "node_swap_used_bytes", total - free, &[], None);
            self.push(out, "node_swap_total_bytes", *total, &[], None);
        }
        if let Some(v) = mem.get("MemAvailable") {
            self.push(out, "node_memory_available_bytes", *v, &[], None);
        }
        if mem.contains_key("Cached") || mem.contains_key("Buffers") {
            let cache = mem.get("Cached").copied().unwrap_or(0.0)
                + mem.get("Buffers").copied().unwrap_or(0.0)
                + mem.get("SReclaimable").copied().unwrap_or(0.0);
            self.push(out, "node_memory_cache_bytes", cache, &[], None);
        }
        let load = read(self.proc_root.join("loadavg"));
        for (value, metric) in
            load.split_whitespace()
                .zip(["node_load1", "node_load5", "node_load15"])
        {
            if let Ok(value) = value.parse::<f64>() {
                self.push(out, metric, value, &[], None);
            }
        }
        for cpu in entries(&self.sys_root.join("devices/system/cpu")) {
            let name = cpu.file_name().unwrap_or_default().to_string_lossy();
            let Some(index) = name.strip_prefix("cpu") else {
                continue;
            };
            if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let frequency = read(cpu.join("cpufreq/scaling_cur_freq"));
            if let Ok(khz) = frequency.trim().parse::<f64>() {
                self.push(
                    out,
                    "node_cpu_frequency_hertz",
                    khz * 1000.0,
                    &[("cpu", index)],
                    None,
                );
            }
        }

        for line in read(self.proc_root.join("net/dev")).lines() {
            let Some((name, values)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim();
            let v: Vec<f64> = values
                .split_whitespace()
                .filter_map(|x| x.parse().ok())
                .collect();
            if v.len() < 16 {
                continue;
            }
            for (index, metric) in [
                (0, "node_network_receive_bytes_per_second"),
                (8, "node_network_transmit_bytes_per_second"),
                (1, "node_network_receive_packets_per_second"),
                (9, "node_network_transmit_packets_per_second"),
                (2, "node_network_receive_errors_per_second"),
                (10, "node_network_transmit_errors_per_second"),
                (3, "node_network_receive_drops_per_second"),
                (11, "node_network_transmit_drops_per_second"),
            ] {
                if let Some(rate) = self.rate(format!("net:{name}:{index}"), v[index]) {
                    self.push(out, metric, rate, &[("interface", name)], None);
                }
            }
        }

        for line in read(self.proc_root.join("diskstats")).lines() {
            let f: Vec<_> = line.split_whitespace().collect();
            if f.len() < 14 {
                continue;
            }
            let device = f[2];
            if device.starts_with("loop") || device.starts_with("ram") {
                continue;
            }
            for (index, metric, multiplier) in [
                (5, "node_disk_read_bytes_per_second", 512.0),
                (9, "node_disk_write_bytes_per_second", 512.0),
                (3, "node_disk_read_iops", 1.0),
                (7, "node_disk_write_iops", 1.0),
            ] {
                if let Ok(value) = f[index].parse::<f64>() {
                    if let Some(rate) =
                        self.rate(format!("disk:{device}:{index}"), value * multiplier)
                    {
                        self.push(out, metric, rate, &[("device", device)], None);
                    }
                }
            }
            for (ops, ticks, operation) in [(3, 6, "read"), (7, 10, "write")] {
                if let (Ok(n), Ok(t)) = (f[ops].parse::<f64>(), f[ticks].parse::<f64>()) {
                    let key = format!("{device}:{operation}");
                    if let Some((pn, pt)) = self.previous_disk.insert(key, (n, t)) {
                        if n > pn && t >= pt {
                            self.push(
                                out,
                                &format!("node_disk_{operation}_latency_seconds"),
                                (t - pt) / (n - pn) / 1000.0,
                                &[("device", device)],
                                None,
                            );
                        }
                    }
                }
            }
        }

        let disks = sysinfo::Disks::new_with_refreshed_list();
        for d in disks.list() {
            let mount = d.mount_point().to_string_lossy().to_string();
            self.push(
                out,
                "node_disk_total_bytes",
                d.total_space() as f64,
                &[("mount", &mount)],
                None,
            );
            self.push(
                out,
                "node_disk_used_bytes",
                d.total_space().saturating_sub(d.available_space()) as f64,
                &[("mount", &mount)],
                None,
            );
            if let Some((total, free)) = crate::containers::inodes(d.mount_point()) {
                self.push(
                    out,
                    "node_disk_inodes_total",
                    total as f64,
                    &[("mount", &mount)],
                    None,
                );
                self.push(
                    out,
                    "node_disk_inodes_used",
                    total.saturating_sub(free) as f64,
                    &[("mount", &mount)],
                    None,
                );
            }
        }

        let mut hwmon_temperature = false;
        for sensor in entries(&self.sys_root.join("class/hwmon")) {
            let sensor_name = read(sensor.join("name")).trim().to_string();
            for file in entries(&sensor) {
                let name = file
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let (metric, divisor) = if name.starts_with("temp") && name.ends_with("_input") {
                    ("node_temperature_celsius", 1000.0)
                } else if name.starts_with("fan") && name.ends_with("_input") {
                    ("node_fan_rpm", 1.0)
                } else if name.starts_with("power") && name.ends_with("_input") {
                    ("node_power_watts", 1_000_000.0)
                } else if name.starts_with("power") && name.ends_with("_average") {
                    let input = name.replace("_average", "_input");
                    if sensor.join(input).exists() {
                        continue;
                    }
                    ("node_power_watts", 1_000_000.0)
                } else {
                    continue;
                };
                if let Ok(value) = read(&file).trim().parse::<f64>() {
                    if !value.is_finite() {
                        continue;
                    }
                    let prefix = name.rsplit_once('_').map(|(a, _)| a).unwrap_or(&name);
                    let custom = read(sensor.join(format!("{prefix}_label")));
                    let device = sensor.file_name().unwrap_or_default().to_string_lossy();
                    let label = if custom.trim().is_empty() {
                        format!("{sensor_name}/{name}")
                    } else {
                        format!("{sensor_name}/{}", custom.trim())
                    };
                    if metric == "node_temperature_celsius" {
                        hwmon_temperature = true;
                    }
                    self.push(
                        out,
                        metric,
                        value / divisor,
                        &[("sensor", &label), ("hwmon", &device)],
                        None,
                    );
                }
            }
        }
        if !hwmon_temperature {
            for zone in entries(&self.sys_root.join("class/thermal")) {
                let name = zone.file_name().unwrap_or_default().to_string_lossy();
                if !name.starts_with("thermal_zone") {
                    continue;
                }
                if let Ok(v) = read(zone.join("temp")).trim().parse::<f64>() {
                    let kind = read(zone.join("type"));
                    let label = format!("{}/{name}", kind.trim());
                    self.push(
                        out,
                        "node_temperature_celsius",
                        v / 1000.0,
                        &[("sensor", &label)],
                        None,
                    );
                }
            }
        }

        let cgroups = crate::containers::find(&self.cgroup_root, &self.mapping);
        if self.cgroup_root.join("k8s.io").is_dir() {
            self.mapping.index_processes(&self.proc_root);
        }
        let mut mapped = Vec::new();
        for path in cgroups {
            if self.mapping.is_pause_container(&path, &self.proc_root) {
                continue;
            }
            let r = self
                .mapping
                .resolve_with_proc(&path, &self.resource, &self.proc_root);
            self.container(&path, &r, out);
            mapped.push((path, r));
        }
        let networks = crate::containers::pod_networks(&self.proc_root, &self.cgroup_root, &mapped);
        let mut reported = std::collections::BTreeSet::new();
        for (_, r) in &mapped {
            if r.pod_uid.is_empty() || !reported.insert(r.pod_uid.clone()) {
                continue;
            }
            let mut pod = r.clone();
            pod.container.clear();
            let network = if self.mapping.uses_host_network(r) {
                None
            } else {
                networks.get(&r.pod_uid)
            };
            self.push(
                out,
                "pod_network_available",
                if network.is_some() { 1.0 } else { 0.0 },
                &[],
                Some(pod.clone()),
            );
            if let Some((_, net)) = network {
                for line in net.lines() {
                    let Some((name, values)) = line.split_once(':') else {
                        continue;
                    };
                    let name = name.trim();
                    if name == "lo" {
                        continue;
                    }
                    let v: Vec<f64> = values
                        .split_whitespace()
                        .filter_map(|x| x.parse().ok())
                        .collect();
                    if v.len() < 16 {
                        continue;
                    }
                    for (index, metric) in [
                        (0, "pod_network_receive_bytes_per_second"),
                        (8, "pod_network_transmit_bytes_per_second"),
                        (1, "pod_network_receive_packets_per_second"),
                        (9, "pod_network_transmit_packets_per_second"),
                        (2, "pod_network_receive_errors_per_second"),
                        (10, "pod_network_transmit_errors_per_second"),
                        (3, "pod_network_receive_drops_per_second"),
                        (11, "pod_network_transmit_drops_per_second"),
                    ] {
                        let key = format!("podnet:{}:{name}:{index}", pod.pod_uid);
                        if let Some(rate) = self.rate(key, v[index]) {
                            self.push(out, metric, rate, &[("interface", name)], Some(pod.clone()));
                        }
                    }
                }
            }
        }
    }

    fn container(&mut self, path: &Path, r: &Resource, out: &mut Vec<MetricRecord>) {
        let id = path.to_string_lossy().to_string();
        for (file, metric) in [
            ("memory.current", "container_memory_usage_bytes"),
            ("memory.max", "container_memory_limit_bytes"),
            ("memory.swap.current", "container_memory_swap_bytes"),
            ("pids.current", "container_processes"),
        ] {
            if let Ok(value) = read(path.join(file)).trim().parse::<f64>() {
                self.push(out, metric, value, &[], Some(r.clone()));
            }
        }
        let memory = pairs(&read(path.join("memory.stat")));
        if let (Ok(current), Some(inactive)) = (
            read(path.join("memory.current")).trim().parse::<f64>(),
            memory.get("inactive_file"),
        ) {
            self.push(
                out,
                "container_memory_working_set_bytes",
                (current - inactive).max(0.0),
                &[],
                Some(r.clone()),
            );
        }
        let cpu = pairs(&read(path.join("cpu.stat")));
        for (key, metric, suffix, divisor) in [
            ("usage_usec", "container_cpu_cores", "cpu", 1_000_000.0),
            (
                "throttled_usec",
                "container_cpu_throttled_seconds_per_second",
                "throttle",
                1_000_000.0,
            ),
            (
                "nr_throttled",
                "container_cpu_throttled_periods_per_second",
                "throttle_periods",
                1.0,
            ),
            (
                "nr_periods",
                "container_cpu_periods_per_second",
                "periods",
                1.0,
            ),
        ] {
            if let Some(v) = cpu.get(key) {
                if let Some(rate) = self.rate(format!("cg:{id}:{suffix}"), *v) {
                    self.push(out, metric, rate / divisor, &[], Some(r.clone()));
                }
            }
        }
        if let Some(v) = cpu.get("usage_usec") {
            self.counter(out, "container_cpu_usage_seconds_total", v / 1_000_000.0, r);
        }
        let events = pairs(&read(path.join("memory.events")));
        if let Some(v) = events.get("oom_kill") {
            self.push(out, "container_oom_kills", *v, &[], Some(r.clone()));
        }
        if let Some(v) = events.get("oom") {
            self.push(out, "container_oom_events", *v, &[], Some(r.clone()));
        }
        for line in read(path.join("io.stat")).lines() {
            let mut fields = line.split_whitespace();
            let Some(device) = fields.next() else {
                continue;
            };
            for field in fields {
                let Some((key, value)) = field.split_once('=') else {
                    continue;
                };
                let metric = match key {
                    "rbytes" => "container_disk_read_bytes_per_second",
                    "wbytes" => "container_disk_write_bytes_per_second",
                    "rios" => "container_disk_read_iops",
                    "wios" => "container_disk_write_iops",
                    _ => continue,
                };
                if let Ok(value) = value.parse::<f64>() {
                    if let Some(rate) = self.rate(format!("cg:{id}:io:{device}:{key}"), value) {
                        self.push(out, metric, rate, &[("device", device)], Some(r.clone()));
                    }
                }
            }
        }
    }

    fn counter(&self, out: &mut Vec<MetricRecord>, name: &str, value: f64, r: &Resource) {
        let before = out.len();
        self.push(out, name, value, &[], Some(r.clone()));
        if out.len() > before {
            out[before].metric_type = MetricType::Counter;
        }
    }
}

fn pairs(text: &str) -> BTreeMap<String, f64> {
    text.lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            Some((f.next()?.to_string(), f.next()?.parse().ok()?))
        })
        .collect()
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn entries(path: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(path)
        .map(|e| e.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

pub fn parse_prometheus(text: &str, resource: &Resource, limit: usize) -> Vec<MetricRecord> {
    let mut types: BTreeMap<String, MetricType> = BTreeMap::new();
    let mut out = vec![];
    let mut seen = std::collections::BTreeSet::new();
    if limit == 0 {
        return out;
    }
    let timestamp = now_ms();
    for line in text.lines() {
        let line = line.trim();
        if let Some(t) = line.strip_prefix("# TYPE ") {
            let mut f = t.split_whitespace();
            if let (Some(name), Some(kind)) = (f.next(), f.next()) {
                let kind = match kind {
                    "counter" => MetricType::Counter,
                    "histogram" => MetricType::Histogram,
                    _ => MetricType::Gauge,
                };
                types.insert(name.into(), kind);
            }
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let split = line.find(['{', ' ', '\t']).unwrap_or(line.len());
        let name = &line[..split];
        let mut rest = &line[split..];
        let mut labels = BTreeMap::new();
        if rest.starts_with('{') {
            let Some((parsed, remaining)) = parse_labels(&rest[1..]) else {
                continue;
            };
            labels = parsed;
            rest = remaining;
        }
        let Some(value) = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<f64>().ok())
        else {
            continue;
        };
        if !value.is_finite()
            || name.is_empty()
            || name.len() > 256
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')
            || labels.len() > 64
        {
            continue;
        }
        if !seen.insert((name.to_string(), labels.clone())) {
            continue;
        }
        let base = name
            .strip_suffix("_bucket")
            .or_else(|| name.strip_suffix("_sum"))
            .or_else(|| name.strip_suffix("_count"));
        let metric_type = types
            .get(name)
            .copied()
            .or_else(|| base.and_then(|b| types.get(b).copied()))
            .unwrap_or_default();
        out.push(MetricRecord {
            timestamp,
            record_id: uuid::Uuid::new_v4().to_string(),
            resource: resource.clone(),
            name: name.into(),
            metric_type,
            value,
            labels,
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn parse_labels(mut s: &str) -> Option<(BTreeMap<String, String>, &str)> {
    let mut labels = BTreeMap::new();
    loop {
        s = s.trim_start_matches([' ', ',']);
        if let Some(rest) = s.strip_prefix('}') {
            return Some((labels, rest));
        }
        let (key, rest) = s.split_once('=')?;
        let rest = rest.strip_prefix('"')?;
        let mut value = String::new();
        let mut escaped = false;
        let mut end = None;
        for (i, c) in rest.char_indices() {
            if escaped {
                value.push(match c {
                    'n' => '\n',
                    other => other,
                });
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                end = Some(i);
                break;
            } else {
                value.push(c);
            }
        }
        let end = end?;
        labels.insert(key.trim().to_string(), value);
        s = &rest[end + 1..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prometheus_metrics() {
        let text = r#"
# TYPE http_requests_total counter
http_requests_total{path="/a,b",status="200"} 12
# TYPE http_request_duration_seconds histogram
http_request_duration_seconds_bucket{le="+Inf"} 12
invalid NaN
"#;
        let m = parse_prometheus(text, &Resource::default(), 100);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].labels["path"], "/a,b");
        assert_eq!(m[0].metric_type, MetricType::Counter);
        assert_eq!(m[1].metric_type, MetricType::Histogram);
    }

    #[test]
    fn collects_linux_metrics() {
        let dir = std::env::temp_dir().join(format!("pertisk-proc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stat"), "cpu 100 0 0 100 0 0 0 0\n").unwrap();
        std::fs::write(
            dir.join("meminfo"),
            "MemTotal: 1000 kB\nMemAvailable: 250 kB\n",
        )
        .unwrap();
        let p = dir.to_str().unwrap();
        let mut c = Collector::new(p, p, p, Resource::default());
        c.collect();
        std::fs::write(dir.join("stat"), "cpu 150 0 0 150 0 0 0 0\n").unwrap();
        let m = c.collect();
        assert_eq!(
            m.iter()
                .find(|m| m.name == "node_cpu_usage_percent")
                .unwrap()
                .value,
            50.0
        );
        assert_eq!(
            m.iter()
                .find(|m| m.name == "node_memory_usage_percent")
                .unwrap()
                .value,
            75.0
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn collects_mapped_container_metrics_and_reports_missing_sensors() {
        let dir = std::env::temp_dir().join(format!("pertisk-cg-{}", uuid::Uuid::new_v4()));
        let proc = dir.join("proc");
        let sys = dir.join("sys");
        let cg = dir.join("cg");
        let id = "a".repeat(64);
        let container = cg
            .join("kubepods.slice")
            .join("kubepods-burstable.slice")
            .join("kubepods-burstable-podabc_def.slice")
            .join(format!("cri-containerd-{id}.scope"));
        std::fs::create_dir_all(&container).unwrap();
        std::fs::create_dir_all(proc.join("42/net")).unwrap();
        std::fs::create_dir_all(sys.join("devices/system/cpu/cpu0/cpufreq")).unwrap();
        std::fs::write(proc.join("stat"), "cpu 100 0 0 100 0 0 0 0\n").unwrap();
        std::fs::write(
            proc.join("meminfo"),
            "MemTotal: 1000 kB\nMemAvailable: 250 kB\nCached: 100 kB\nBuffers: 20 kB\n",
        )
        .unwrap();
        std::fs::write(
            sys.join("devices/system/cpu/cpu0/cpufreq/scaling_cur_freq"),
            "2000000",
        )
        .unwrap();
        std::fs::write(container.join("memory.current"), "1000").unwrap();
        std::fs::write(container.join("memory.stat"), "inactive_file 200\n").unwrap();
        std::fs::write(container.join("cpu.stat"), "usage_usec 100\n").unwrap();
        std::fs::write(
            container.join("io.stat"),
            "8:0 rbytes=10 wbytes=20 rios=1 wios=2\n",
        )
        .unwrap();
        std::fs::write(container.join("memory.events"), "oom 1\noom_kill 1\n").unwrap();
        std::fs::write(container.join("cgroup.procs"), "42\n").unwrap();
        std::fs::write(
            proc.join("42/net/dev"),
            "eth0: 1 2 0 0 0 0 0 0 3 4 0 0 0 0 0 0\n",
        )
        .unwrap();

        let pods = vec![serde_json::json!({
            "metadata":{"name":"web","namespace":"default","uid":"abc-def"},
            "status":{"containerStatuses":[{"name":"app","containerID":format!("containerd://{id}")}]}
        })];
        let mut c = Collector::new(
            proc.to_str().unwrap(),
            sys.to_str().unwrap(),
            cg.to_str().unwrap(),
            Resource::default(),
        );
        c.set_pods(&pods);
        let first = c.collect();
        let find = |items: &[MetricRecord], name: &str| -> MetricRecord {
            items.iter().find(|m| m.name == name).unwrap().clone()
        };
        let mem = find(&first, "container_memory_usage_bytes");
        assert_eq!(mem.resource.pod, "web");
        assert_eq!(mem.resource.container, "app");
        assert_eq!(
            find(&first, "container_memory_working_set_bytes").value,
            800.0
        );
        assert_eq!(
            find(&first, "node_cpu_frequency_hertz").value,
            2_000_000_000.0
        );
        assert_eq!(
            find(&first, "node_memory_cache_bytes").value,
            120.0 * 1024.0
        );
        assert_eq!(find(&first, "pod_network_available").value, 1.0);
        let sensors: Vec<_> = first
            .iter()
            .filter(|m| m.name == "node_sensor_available")
            .collect();
        assert!(sensors
            .iter()
            .any(|m| m.labels["sensor"] == "temperature" && m.value == 0.0));

        std::fs::write(
            container.join("io.stat"),
            "8:0 rbytes=110 wbytes=220 rios=3 wios=4\n",
        )
        .unwrap();
        std::fs::create_dir_all(sys.join("class/hwmon/hwmon0")).unwrap();
        std::fs::write(sys.join("class/hwmon/hwmon0/name"), "core").unwrap();
        std::fs::write(sys.join("class/hwmon/hwmon0/temp1_input"), "45000").unwrap();
        let second = c.collect();
        assert!(find(&second, "container_disk_read_bytes_per_second").value > 0.0);
        assert_eq!(find(&second, "node_temperature_celsius").value, 45.0);
        assert!(second.iter().any(|m| m.name == "node_sensor_available"
            && m.labels["sensor"] == "temperature"
            && m.value == 1.0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn limits_prometheus_cardinality() {
        let text = "a 1\na 1\nb 2\nc 3\n";
        assert!(parse_prometheus(text, &Resource::default(), 0).is_empty());
        let m = parse_prometheus(text, &Resource::default(), 2);
        assert_eq!(m.len(), 2);
        assert_eq!(m[1].name, "b");
    }
}
