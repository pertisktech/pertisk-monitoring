import { useEffect, useState } from "react";
import { LogContext, LogVolume, RelatedEvents, ResourceDetails, VirtualLogs } from "./explore";
import { SavedSearches } from "./saved-searches";
import { PromQL } from "./promql";
import { useQuery } from "@tanstack/react-query";
import { Download, Pause, Play } from "lucide-react";
import { PageHeading, Status } from "@/components/ops/shared";
import { Button } from "@/components/ui/button";
import {
  api,
  expandRange,
  formatValue,
  unitFor,
  useApi,
  usePost,
  useRefreshInterval,
  type AlertState,
  type Cursor,
  type EventRecord,
  type KubeResource,
  type LogRecord,
  type MetricResult,
  type Page,
  type SystemInfo,
  type User,
} from "@/lib/api";
import {
  Details,
  Empty,
  ErrorBox,
  MetricChart,
  Panel,
  queryFor,
  Stat,
  Table,
  time,
  useFilters,
} from "./common";

function useResources() {
  const q = useApi<KubeResource[]>("/resources/all");
  const { filters: f } = useFilters();
  const items = (q.data ?? []).filter(
    (r) =>
      (!f.cluster || r.resource.cluster_id === f.cluster) &&
      (!f.namespace || r.resource.namespace === f.namespace) &&
      (!f.node || r.resource.node === f.node) &&
      (!f.pod || r.resource.pod === f.pod),
  );
  return { ...q, items };
}

export function Overview() {
  const { filters: f, openLogs } = useFilters();
  const resources = useResources();
  const system = useApi<SystemInfo>("/system");
  const me = useApi<User>("/auth/me");
  const unrestricted = !!me.data && !me.data.scope.cluster_id && !me.data.scope.namespace;
  const alerts = useApi<AlertState[]>("/alerts/active", unrestricted);
  const errors = usePost<Page<LogRecord>>("/logs/search", {
    ...queryFor(f),
    severity: "error",
    limit: 8,
  });
  const nodes = new Set(resources.items.filter((r) => r.kind === "Node").map((r) => r.name));
  for (const a of system.data?.agents ?? []) {
    if ((!f.cluster || a.cluster_id === f.cluster) && (!f.node || a.node === f.node))
      nodes.add(a.node);
  }
  const pods = resources.items.filter((r) => r.kind === "Pod");
  return (
    <>
      <PageHeading
        title="Overview"
        description="Health and performance of your Kubernetes clusters."
      />
      <ErrorBox error={resources.error || system.error} />
      <div className="mon-stats">
        <Stat
          label="Nodes"
          value={nodes.size}
          detail={`${system.data?.agents.filter((a) => Date.now() - a.timestamp < 120000).length ?? 0} agents reporting`}
        />
        <Stat
          label="Pods"
          value={pods.length}
          detail={`${pods.filter((p) => p.status === "Running").length} running`}
        />
        <Stat
          label="Error logs"
          value={`${errors.data?.items.length ?? 0}${errors.data?.next_cursor ? "+" : ""}`}
          detail="In the selected time range"
        />
        <Stat
          label="Active alerts"
          value={unrestricted ? (alerts.data?.length ?? 0) : "—"}
          detail={`Database ${system.data?.database ?? "connecting"}`}
        />
      </div>
      <div className="mon-grid">
        <MetricChart name="node_cpu_usage_percent" title="CPU usage" nodeLevel />
        <MetricChart name="node_memory_usage_percent" title="Memory usage" nodeLevel />
      </div>
      <Panel
        title="Recent errors"
        actions={
          <Button variant="outline" size="sm" onClick={() => openLogs()}>
            Open log explorer
          </Button>
        }
      >
        <ErrorBox error={errors.error} />
        <Table
          columns={["Time", "Pod", "Message"]}
          rows={(errors.data?.items ?? []).map((l) => ({
            key: l.record_id,
            cells: [time(l.timestamp), l.resource.pod || l.resource.node, l.message],
          }))}
          empty="No error logs in the selected time range."
        />
      </Panel>
    </>
  );
}

function healthy(status: string) {
  return ["Running", "Ready", "Active", "Succeeded", "Completed"].includes(status);
}

export function ResourcesPage({ nodes = false }: { nodes?: boolean }) {
  const resources = useResources();
  const system = useApi<SystemInfo>("/system", nodes);
  const { filters: f, setFilters } = useFilters();
  const [kind, setKind] = useState(nodes ? "Node" : "Pod");
  const [search, setSearch] = useState("");
  const [showDeleted, setShowDeleted] = useState(false);
  const deleted = useApi<KubeResource[]>("/deleted-resources", showDeleted && !nodes);
  const [selected, setSelected] = useState<KubeResource | null>(null);
  const kinds = Array.from(
    new Set([
      "Pod",
      "Deployment",
      "StatefulSet",
      "DaemonSet",
      "Job",
      "CronJob",
      "Service",
      "Namespace",
      ...resources.items.map((r) => r.kind),
    ]),
  ).filter((k) => k !== "Node");
  const deletedItems = (deleted.data ?? []).filter(
    (r) =>
      (!f.cluster || r.resource.cluster_id === f.cluster) &&
      (!f.namespace || r.resource.namespace === f.namespace) &&
      (!f.node || r.resource.node === f.node) &&
      (!f.pod || r.resource.pod === f.pod),
  );
  const rows = [...resources.items, ...(showDeleted && !nodes ? deletedItems : [])].filter(
    (r) => r.kind === kind && r.name.toLowerCase().includes(search.toLowerCase()),
  );
  const agents = (system.data?.agents ?? []).filter(
    (a) =>
      (!f.cluster || a.cluster_id === f.cluster) &&
      (!f.node || a.node === f.node) &&
      a.node.toLowerCase().includes(search.toLowerCase()),
  );
  return (
    <>
      <PageHeading
        title={nodes ? "Nodes" : "Workloads & pods"}
        description={
          nodes
            ? "Kubernetes nodes and the agents collecting their telemetry."
            : "Inspect workload health, restarts, and resource allocation."
        }
      />
      <ErrorBox error={resources.error || (showDeleted ? deleted.error : null)} />
      <div className="mon-filters">
        {!nodes && (
          <select aria-label="Resource kind" value={kind} onChange={(e) => setKind(e.target.value)}>
            {kinds.map((k) => (
              <option key={k}>{k}</option>
            ))}
          </select>
        )}
        <input
          aria-label="Search resources"
          placeholder="Search resources…"
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        {!nodes && (
          <label>
            <input
              type="checkbox"
              checked={showDeleted}
              onChange={(e) => setShowDeleted(e.target.checked)}
            />{" "}
            Show deleted resources
          </label>
        )}
      </div>
      <Panel title={nodes ? "Kubernetes nodes" : kind}>
        {resources.isPending ? (
          <Empty>Loading…</Empty>
        ) : (
          <Table
            columns={["Name", "Namespace", "Node", "Status", "Restarts", ""]}
            rows={rows.map((r) => ({
              key: `${r.kind}/${r.uid}`,
              cells: [
                <button className="mon-link" onClick={() => setSelected(r)}>
                  {r.name}
                </button>,
                r.resource.namespace || "—",
                r.resource.node || "—",
                <Status error={!healthy(r.status)}>{r.status}</Status>,
                String(r.details?.["restarts"] ?? 0),
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() =>
                    setFilters(
                      nodes
                        ? { node: r.name }
                        : { namespace: r.resource.namespace, pod: r.kind === "Pod" ? r.name : "" },
                    )
                  }
                >
                  Filter
                </Button>,
              ],
            }))}
          />
        )}
      </Panel>
      {nodes && (
        <>
          <Panel title="Collection agents">
            <Table
              columns={["Node", "Cluster", "Last heartbeat", "Queued batches", "Dropped records"]}
              rows={agents.map((a) => ({
                key: `${a.cluster_id}/${a.node}`,
                cells: [
                  <button className="mon-link" onClick={() => setFilters({ node: a.node })}>
                    {a.node}
                  </button>,
                  a.cluster_id,
                  time(a.timestamp),
                  a.queued,
                  a.dropped,
                ],
              }))}
            />
          </Panel>
          <div className="mon-grid">
            <MetricChart name="node_cpu_usage_percent" title="CPU usage" nodeLevel />
            <MetricChart name="node_memory_usage_percent" title="Memory usage" nodeLevel />
          </div>
        </>
      )}
      {!nodes && (
        <div className="mon-grid">
          <MetricChart name="container_cpu_cores" title="Container CPU cores" aggregation="sum" />
          <MetricChart
            name="container_memory_usage_bytes"
            title="Container memory"
            aggregation="sum"
          />
        </div>
      )}
      <Details
        title={selected?.name ?? "Resource"}
        value={selected}
        onClose={() => setSelected(null)}
      >
        {selected && (
          <ResourceDetails
            resource={selected}
            onSelect={setSelected}
            onClose={() => setSelected(null)}
          />
        )}
      </Details>
    </>
  );
}

export function Hardware() {
  const { filters: f } = useFilters();
  const q = queryFor({ ...f, namespace: "", pod: "" });
  const temp = usePost<MetricResult>("/metrics/query", { ...q, name: "node_temperature_celsius" });
  const fan = usePost<MetricResult>("/metrics/query", { ...q, name: "node_fan_rpm" });
  const disk = usePost<MetricResult>("/metrics/query", { ...q, name: "node_disk_used_bytes" });
  const power = usePost<MetricResult>("/metrics/query", { ...q, name: "node_power_watts" });
  const gpu = usePost<MetricResult>("/metrics/query", { ...q, name: "gpu_utilization_percent" });
  const gpuMemory = usePost<MetricResult>("/metrics/query", {
    ...q,
    name: "gpu_memory_used_bytes",
  });
  const gpuTemp = usePost<MetricResult>("/metrics/query", {
    ...q,
    name: "gpu_temperature_celsius",
  });
  const gpuPower = usePost<MetricResult>("/metrics/query", { ...q, name: "gpu_power_watts" });
  const gpus = [
    ...(gpu.data?.latest ?? []),
    ...(gpuMemory.data?.latest ?? []),
    ...(gpuTemp.data?.latest ?? []),
    ...(gpuPower.data?.latest ?? []),
  ];
  const sensors = [
    ...(temp.data?.latest ?? []),
    ...(fan.data?.latest ?? []),
    ...(power.data?.latest ?? []),
    ...(disk.data?.latest ?? []),
  ];
  const availability = [
    { label: "Temperature", query: temp },
    { label: "Fan speed", query: fan },
    { label: "Power", query: power },
    { label: "GPU", query: gpu },
  ];
  return (
    <>
      <PageHeading
        title="Hardware"
        description="CPU, memory, storage, network, and hardware sensors on each node."
      />
      <div className="mon-grid">
        <MetricChart name="node_cpu_usage_percent" title="CPU usage" nodeLevel />
        <MetricChart name="node_memory_usage_percent" title="Memory usage" nodeLevel />
        <MetricChart name="node_disk_used_bytes" title="Disk usage" aggregation="sum" nodeLevel />
        <MetricChart
          name="node_disk_read_bytes_per_second"
          title="Disk read throughput"
          aggregation="sum"
          nodeLevel
        />
        <MetricChart
          name="node_disk_write_bytes_per_second"
          title="Disk write throughput"
          aggregation="sum"
          nodeLevel
        />
        <MetricChart
          name="node_network_receive_bytes_per_second"
          title="Network receive"
          aggregation="sum"
          nodeLevel
        />
        <MetricChart
          name="node_network_transmit_bytes_per_second"
          title="Network transmit"
          aggregation="sum"
          nodeLevel
        />
        <MetricChart name="node_temperature_celsius" title="Temperature" nodeLevel />
      </div>
      <Panel title="Sensor availability">
        <div className="mon-padding mon-actions">
          {availability.map(({ label, query }) => (
            <Status key={label} error={!!query.error}>
              {label}:{" "}
              {query.isPending
                ? "Loading…"
                : query.error
                  ? "Error"
                  : query.data?.points.length
                    ? "Available"
                    : "Unavailable or unsupported"}
            </Status>
          ))}
        </div>
      </Panel>
      <Panel title="Sensors and disks">
        <ErrorBox error={temp.error || fan.error || disk.error || power.error} />
        <Table
          columns={["Node", "Measurement", "Device or sensor", "Value"]}
          rows={sensors.map((m) => ({
            key: m.record_id,
            cells: [
              m.resource.node,
              m.name,
              Object.values(m.labels).join(", ") || "—",
              formatValue(m.value, unitFor(m.name)),
            ],
          }))}
          empty="No sensor or disk readings are available."
        />
      </Panel>
      {gpus.length > 0 ? (
        <>
          <div className="mon-grid">
            <MetricChart name="gpu_utilization_percent" title="GPU utilization" />
            <MetricChart name="gpu_memory_used_bytes" title="GPU memory" aggregation="sum" />
          </div>
          <Panel title="GPU readings">
            <Table
              columns={["Node", "Measurement", "GPU", "Value"]}
              rows={gpus.map((m) => ({
                key: m.record_id,
                cells: [
                  m.resource.node,
                  m.name,
                  Object.values(m.labels).join(", ") || "—",
                  formatValue(m.value, unitFor(m.name)),
                ],
              }))}
            />
          </Panel>
        </>
      ) : (
        <Panel title="GPUs">
          <ErrorBox error={gpu.error || gpuMemory.error || gpuTemp.error || gpuPower.error} />
          <Empty>
            {gpu.isPending
              ? "Loading…"
              : "No GPU metrics are available. Enable DCGM exporter collection to monitor GPUs."}
          </Empty>
        </Panel>
      )}
    </>
  );
}

interface PerformanceData {
  requests: number;
  errors: number;
  request_rate: number;
  error_rate: number;
  p50: number | null;
  p95: number | null;
  p99: number | null;
  endpoints: { name: string; requests: number; errors: number }[];
  truncated: boolean;
}

export function Performance() {
  const { filters } = useFilters();
  const q = usePost<PerformanceData>("/performance", queryFor(filters));
  const ms = (v: number | null | undefined) => (v == null ? "—" : `${(v * 1000).toFixed(1)} ms`);
  return (
    <>
      <PageHeading
        title="Performance"
        description="Application throughput, errors, and request latency."
      />
      <ErrorBox error={q.error} />
      {q.data?.truncated && (
        <div className="mon-notice">
          Results are based on the most recent 20,000 samples of each metric.
        </div>
      )}
      <div className="mon-stats">
        <Stat label="Requests / second" value={formatValue(q.data?.request_rate)} />
        <Stat label="Server error rate" value={formatValue(q.data?.error_rate, "%")} />
        <Stat label="p50 latency" value={ms(q.data?.p50)} />
        <Stat label="p95 latency" value={ms(q.data?.p95)} detail={`p99 ${ms(q.data?.p99)}`} />
      </div>
      <div className="mon-grid">
        <MetricChart name="http_requests_total" title="HTTP request rate" aggregation="rate" />
        <MetricChart name="container_cpu_cores" title="Container CPU cores" aggregation="sum" />
        <MetricChart
          name="container_memory_usage_bytes"
          title="Container memory"
          aggregation="sum"
        />
        <MetricChart name="node_memory_usage_percent" title="Node memory saturation" nodeLevel />
      </div>
      <Panel title="Endpoints">
        <Table
          columns={["Endpoint", "Requests", "Server errors"]}
          rows={(q.data?.endpoints ?? []).map((e) => ({
            key: e.name,
            cells: [e.name, formatValue(e.requests), formatValue(e.errors)],
          }))}
        />
      </Panel>
      <PromQL />
      <RelatedEvents query={queryFor(filters)} />
    </>
  );
}

function csvCell(value: string) {
  const safe = /^[=+\-@\t\r]/.test(value) ? `'${value}` : value;
  return `"${safe.replace(/"/g, '""')}"`;
}

export function Logs() {
  const { filters: f } = useFilters();
  const [search, setSearch] = useState("");
  const [submitted, setSubmitted] = useState("");
  const [severity, setSeverity] = useState("");
  const [live, setLive] = useState(false);
  const [liveLogs, setLiveLogs] = useState<LogRecord[]>([]);
  const [connection, setConnection] = useState("connecting");
  const [selected, setSelected] = useState<LogRecord | null>(null);
  const [older, setOlder] = useState<LogRecord[]>([]);
  const [olderCursor, setOlderCursor] = useState<Cursor | null | undefined>(undefined);
  const [pageError, setPageError] = useState<unknown>(null);
  const body = {
    ...queryFor(f),
    ...(submitted ? { search: submitted } : {}),
    ...(severity ? { severity } : {}),
    limit: 100,
  };
  const bodyKey = JSON.stringify(body);
  const [paused, setPaused] = useState(false);
  const [frozen, setFrozen] = useState<Page<LogRecord> | null>(null);
  const q = usePost<Page<LogRecord>>("/logs/search", body, !live && !paused);

  useEffect(() => {
    setPaused(false);
    setFrozen(null);
  }, [bodyKey]);

  useEffect(() => {
    setOlder([]);
    setOlderCursor(undefined);
    setLiveLogs([]);
    setPageError(null);
  }, [bodyKey, live]);

  useEffect(() => {
    if (!live) return;
    setConnection("connecting");
    let source: EventSource;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let attempts = 0;
    let closed = false;

    const connect = () => {
      if (closed) return;
      source = new EventSource("/api/v1/logs/stream");
      source.onopen = () => {
        attempts = 0;
        setConnection("connected");
      };
      source.onerror = () => {
        setConnection("reconnecting");
        if (source.readyState === EventSource.CLOSED && !closed) {
          source.close();
          const delay = Math.min(1000 * 2 ** attempts++, 30000);
          retry = setTimeout(connect, delay);
        }
      };
      source.addEventListener("lagged", () =>
        setConnection("connected; some messages were skipped"),
      );
      source.addEventListener("log", onLog);
    };
    const onLog = (event: Event) => {
      const log = JSON.parse((event as MessageEvent).data) as LogRecord;
      const r = log.resource;
      if (
        (f.cluster && r.cluster_id !== f.cluster) ||
        (f.namespace && r.namespace !== f.namespace) ||
        (f.node && r.node !== f.node) ||
        (f.pod && r.pod !== f.pod) ||
        (severity && log.severity !== severity) ||
        (submitted && !log.message.toLowerCase().includes(submitted.toLowerCase()))
      )
        return;
      setLiveLogs((prev) => [log, ...prev].slice(0, 500));
    };
    connect();
    return () => {
      closed = true;
      if (retry) clearTimeout(retry);
      source?.close();
    };
  }, [live, f, severity, submitted]);

  const historical = paused && frozen ? frozen : q.data;
  const seen = new Set<string>();
  const logs = (live ? liveLogs : [...(historical?.items ?? []), ...older]).filter((l) => {
    const key = `${l.resource.cluster_id}/${l.timestamp}/${l.record_id}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
  const cursor = olderCursor === undefined ? historical?.next_cursor : olderCursor;

  async function loadMore() {
    if (!cursor) return;
    try {
      const page = await api<Page<LogRecord>>("/logs/search", { body: { ...body, cursor } });
      setOlder((prev) => [...prev, ...page.items]);
      setOlderCursor(page.next_cursor);
    } catch (e) {
      setPageError(e);
    }
  }

  function exportCsv() {
    const rows = [
      ["timestamp", "severity", "namespace", "pod", "message"],
      ...logs.map((l) => [
        new Date(l.timestamp).toISOString(),
        l.severity,
        l.resource.namespace,
        l.resource.pod,
        l.message,
      ]),
    ];
    const blob = new Blob([rows.map((r) => r.map(csvCell).join(",")).join("\n")], {
      type: "text/csv",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "pertisk-logs.csv";
    a.click();
    URL.revokeObjectURL(url);
  }

  return (
    <>
      <PageHeading
        title="Log explorer"
        description="Search container logs or follow new messages as they arrive."
        actions={
          <>
            <Button variant="outline" onClick={exportCsv} disabled={!logs.length}>
              <Download size={15} /> Export CSV
            </Button>
            {!live && (
              <Button
                variant="outline"
                onClick={() => {
                  if (!paused) setFrozen(q.data ?? null);
                  else setFrozen(null);
                  setPaused(!paused);
                }}
              >
                {paused ? "Resume refresh" : "Pause refresh"}
              </Button>
            )}
            <Button onClick={() => setLive(!live)}>
              {live ? <Pause size={15} /> : <Play size={15} />}
              {live ? "Pause live tail" : "Live tail"}
            </Button>
          </>
        }
      />
      <form
        className="mon-filters"
        onSubmit={(e) => {
          e.preventDefault();
          setSubmitted(search);
        }}
      >
        <input
          aria-label="Search logs"
          placeholder="Search log messages…"
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        <select
          aria-label="Severity"
          value={severity}
          onChange={(e) => setSeverity(e.target.value)}
        >
          <option value="">All severities</option>
          {["trace", "debug", "info", "warn", "error", "fatal"].map((s) => (
            <option key={s}>{s}</option>
          ))}
        </select>
        <Button type="submit" variant="outline">
          Search
        </Button>
      </form>
      <SavedSearches
        search={search}
        severity={severity}
        onApply={(text, level) => {
          setSearch(text);
          setSubmitted(text);
          setSeverity(level);
        }}
      />
      <LogVolume logs={logs} truncated={!live && !!cursor} />
      <Panel
        title={live ? "Live logs" : "Historical logs"}
        description={
          live
            ? `Stream ${connection}`
            : `${logs.length} messages loaded${paused ? " · refresh paused" : ""}`
        }
      >
        <ErrorBox error={q.error || pageError} />
        {!live && q.isPending && !frozen ? (
          <Empty>Loading…</Empty>
        ) : logs.length ? (
          <VirtualLogs logs={logs} onSelect={setSelected} />
        ) : (
          <Empty>{live ? "Waiting for new log messages…" : "No logs match these filters."}</Empty>
        )}
        {!live && cursor && (
          <div className="mon-padding">
            <Button variant="outline" onClick={() => void loadMore()}>
              Load more
            </Button>
          </div>
        )}
      </Panel>
      <Details title="Log details" value={selected} onClose={() => setSelected(null)}>
        {selected && <LogContext log={selected} />}
      </Details>
    </>
  );
}

export function Events() {
  const { filters } = useFilters();
  const [selected, setSelected] = useState<EventRecord | null>(null);
  const [cursors, setCursors] = useState<Cursor[]>([]);
  const filterKey = JSON.stringify(filters);
  useEffect(() => setCursors([]), [filterKey]);
  const cursor = cursors[cursors.length - 1];
  const refetchInterval = useRefreshInterval();
  const q = useQuery<Page<EventRecord>, Error>({
    queryKey: ["events", filters, cursor],
    queryFn: () => {
      const params = new URLSearchParams();
      const body = expandRange({ ...queryFor(filters), limit: 100 }) as Record<string, unknown>;
      for (const [k, v] of Object.entries(body)) params.set(k, String(v));
      if (cursor) {
        params.set("cursor_timestamp", String(cursor.timestamp));
        params.set("cursor_id", cursor.record_id);
      }
      return api(`/events?${params}`);
    },
    refetchInterval,
  });
  return (
    <>
      <PageHeading
        title="Events"
        description="Kubernetes events and changes affecting your cluster."
      />
      <ErrorBox error={q.error} />
      <Panel title="Event timeline">
        <Table
          columns={["Time", "Type", "Reason", "Resource", "Message", "Count"]}
          rows={(q.data?.items ?? []).map((e) => ({
            key: e.record_id,
            cells: [
              time(e.timestamp),
              <Status error={e.event_type === "Warning"}>{e.event_type}</Status>,
              <button className="mon-link" onClick={() => setSelected(e)}>
                {e.reason}
              </button>,
              e.resource.pod || e.resource.node || e.resource.namespace || "—",
              e.message,
              e.count,
            ],
          }))}
        />
        <div className="mon-padding mon-actions">
          <Button
            variant="outline"
            disabled={!cursors.length}
            onClick={() => setCursors((c) => c.slice(0, -1))}
          >
            Previous
          </Button>
          <Button
            variant="outline"
            disabled={!q.data?.next_cursor}
            onClick={() => {
              if (q.data?.next_cursor) setCursors((c) => [...c, q.data!.next_cursor!]);
            }}
          >
            Next
          </Button>
        </div>
      </Panel>
      <Details title="Event details" value={selected} onClose={() => setSelected(null)} />
    </>
  );
}
