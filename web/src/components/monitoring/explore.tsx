import { useMemo, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { Bar, BarChart, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { Button } from "@/components/ui/button";
import { Status } from "@/components/ops/shared";
import {
  api,
  expandRange,
  useApi,
  useRefreshInterval,
  type EventRecord,
  type KubeResource,
  type LogRecord,
  type Page,
} from "@/lib/api";
import { Empty, ErrorBox, Panel, Table, time, useFilters } from "./common";

export function downloadJson(name: string, value: unknown) {
  const url = URL.createObjectURL(
    new Blob([JSON.stringify(value, null, 2)], { type: "application/json" }),
  );
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

function eventParams(body: Record<string, unknown>) {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(expandRange(body) as Record<string, unknown>)) {
    if (v !== undefined && v !== null) p.set(k, String(v));
  }
  return p.toString();
}

export function useEvents(body: Record<string, unknown>, enabled = true) {
  const refetchInterval = useRefreshInterval();
  return useQuery<Page<EventRecord>, Error>({
    queryKey: ["api", "/events", body],
    queryFn: () => api(`/events?${eventParams(body)}`),
    enabled,
    refetchInterval,
  });
}

type Container = {
  name?: string;
  image?: string;
  resources?: { requests?: Record<string, string>; limits?: Record<string, string> } | null;
};

function allocation(values?: Record<string, string>) {
  const entries = Object.entries(values ?? {});
  return entries.length ? entries.map(([k, v]) => `${k}: ${v}`).join(", ") : "—";
}

export function ResourceDetails({
  resource: r,
  onSelect,
  onClose,
}: {
  resource: KubeResource;
  onSelect: (r: KubeResource) => void;
  onClose: () => void;
}) {
  const { setFilters } = useFilters();
  const navigate = useNavigate();
  const all = useApi<KubeResource[]>("/resources/all");
  const now = Date.now();
  const eventQuery: Record<string, unknown> = {
    cluster_id: r.resource.cluster_id,
    from: now - 24 * 3600_000,
    to: now + 60_000,
    limit: 1000,
  };
  if (r.resource.namespace) eventQuery["namespace"] = r.resource.namespace;
  if (r.kind === "Pod") eventQuery["pod"] = r.name;
  if (r.kind === "Node") eventQuery["node"] = r.name;

  // Keep the query stable while the drawer is open.
  const stable = useMemo(
    () => eventQuery,
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [r.uid],
  );
  const events = useEvents(stable);
  const related = (all.data ?? []).filter((p) => {
    if (p.kind !== "Pod" || p.uid === r.uid || p.resource.cluster_id !== r.resource.cluster_id)
      return false;
    if (r.kind === "Node") return p.resource.node === r.name;
    if (p.resource.namespace !== r.resource.namespace) return false;
    return p.resource.workload_kind === r.kind && p.resource.workload_name === r.name;
  });
  const relatedPods = new Set(related.map((p) => p.name));
  const matchingEvents = (events.data?.items ?? []).filter((e) => {
    if (r.kind === "Pod")
      return e.resource.pod === r.name && (!e.resource.pod_uid || e.resource.pod_uid === r.uid);
    if (r.kind === "Node") return e.resource.node === r.name;
    if (relatedPods.has(e.resource.pod)) return true;
    return !e.resource.pod && e.message.includes(r.name);
  });
  const containers = Array.isArray(r.details["containers"])
    ? (r.details["containers"] as Container[])
    : [];

  function go(to: "/logs" | "/events" | "/hardware" | "/performance") {
    setFilters({
      cluster: r.resource.cluster_id,
      namespace: r.resource.namespace,
      node: r.kind === "Node" ? r.name : r.resource.node,
      pod: r.kind === "Pod" ? r.name : "",
    });
    onClose();
    void navigate({ to });
  }

  return (
    <div className="mon-detail">
      <div className="mon-actions my-4">
        <Button size="sm" onClick={() => go("/logs")}>
          View logs
        </Button>
        <Button size="sm" variant="outline" onClick={() => go("/events")}>
          View events
        </Button>
        <Button
          size="sm"
          variant="outline"
          onClick={() => go(r.kind === "Node" ? "/hardware" : "/performance")}
        >
          View metrics
        </Button>
      </div>
      <dl className="mon-facts">
        <dt>Kind</dt>
        <dd>{r.kind}</dd>
        <dt>Status</dt>
        <dd>
          <Status
            error={!["Running", "Ready", "Active", "Succeeded", "Completed"].includes(r.status)}
          >
            {r.status}
          </Status>
        </dd>
        <dt>Cluster</dt>
        <dd>{r.resource.cluster_id}</dd>
        {r.resource.namespace && (
          <>
            <dt>Namespace</dt>
            <dd>{r.resource.namespace}</dd>
          </>
        )}
        {r.resource.node && (
          <>
            <dt>Node</dt>
            <dd>{r.resource.node}</dd>
          </>
        )}
        {r.kind === "Pod" && (
          <>
            <dt>Workload</dt>
            <dd>
              {r.resource.workload_kind
                ? `${r.resource.workload_kind}/${r.resource.workload_name}`
                : "—"}
            </dd>
            <dt>Restarts</dt>
            <dd>{String(r.details["restarts"] ?? 0)}</dd>
          </>
        )}
      </dl>
      {containers.length > 0 && (
        <>
          <h3>Containers</h3>
          <Table
            columns={["Container", "Requests", "Limits"]}
            rows={containers.map((c, i) => ({
              key: c.name ?? String(i),
              cells: [
                <div>
                  <strong>{c.name}</strong>
                  <div className="mon-muted">{c.image}</div>
                </div>,
                allocation(c.resources?.requests),
                allocation(c.resources?.limits),
              ],
            }))}
          />
        </>
      )}
      {related.length > 0 && (
        <>
          <h3>Pods</h3>
          <Table
            columns={["Pod", "Status", "Restarts"]}
            rows={related.map((p) => ({
              key: p.uid,
              cells: [
                <button className="mon-link" onClick={() => onSelect(p)}>
                  {p.name}
                </button>,
                <Status error={p.status !== "Running" && p.status !== "Succeeded"}>
                  {p.status}
                </Status>,
                String(p.details["restarts"] ?? 0),
              ],
            }))}
          />
        </>
      )}
      <h3>Events in the last 24 hours</h3>
      <ErrorBox error={events.error} />
      {events.isPending ? (
        <Empty>Loading…</Empty>
      ) : (
        <Table
          columns={["Time", "Reason", "Message"]}
          rows={matchingEvents.slice(0, 50).map((e) => ({
            key: e.record_id,
            cells: [time(e.timestamp), e.reason, e.message],
          }))}
          empty="No related events."
        />
      )}
      <details className="mt-4">
        <summary>All resource details</summary>
        <pre className="code-block mon-pre">{JSON.stringify(r, null, 2)}</pre>
      </details>
    </div>
  );
}

export function LogContext({ log }: { log: LogRecord }) {
  const [windowSeconds, setWindowSeconds] = useState(60);
  const q = useQuery<LogRecord[], Error>({
    queryKey: ["api", "log-context", log.resource.cluster_id, log.record_id, windowSeconds],
    queryFn: async () => {
      const r = log.resource;
      const body: Record<string, unknown> = {
        cluster_id: r.cluster_id,
        from: Math.max(1, log.timestamp - windowSeconds * 1000),
        to: log.timestamp + windowSeconds * 1000,
        limit: 1000,
      };
      if (r.namespace) body["namespace"] = r.namespace;
      if (r.pod) body["pod"] = r.pod;
      else if (r.node) body["node"] = r.node;

      // Read backwards from the selected message and forwards in a separate request
      // so a busy interval still includes messages on both sides.
      const [before, after] = await Promise.all([
        api<Page<LogRecord>>("/logs/search", {
          body: { ...body, to: log.timestamp, limit: 100 },
        }),
        api<Page<LogRecord>>("/logs/search", {
          body: { ...body, from: log.timestamp, limit: 1000 },
        }),
      ]);
      const unique = new Map<string, LogRecord>();
      for (const l of [...before.items, ...after.items, log]) {
        if (r.container && l.resource.container !== r.container) continue;
        if (r.pod_uid && l.resource.pod_uid !== r.pod_uid) continue;
        unique.set(`${l.timestamp}/${l.record_id}`, l);
      }
      const sorted = [...unique.values()].sort(
        (a, b) => a.timestamp - b.timestamp || a.record_id.localeCompare(b.record_id),
      );
      const index = sorted.findIndex(
        (l) => l.record_id === log.record_id && l.timestamp === log.timestamp,
      );
      return sorted.slice(Math.max(0, index - 20), index + 21);
    },
  });
  return (
    <div className="mon-detail">
      <pre className="code-block mon-pre">{JSON.stringify(log, null, 2)}</pre>
      <div className="mon-section-heading mt-4">
        <h3>Surrounding logs</h3>
        <select
          aria-label="Context window"
          value={windowSeconds}
          onChange={(e) => setWindowSeconds(Number(e.target.value))}
        >
          <option value={10}>± 10 seconds</option>
          <option value={60}>± 1 minute</option>
          <option value={300}>± 5 minutes</option>
          <option value={900}>± 15 minutes</option>
        </select>
      </div>
      <ErrorBox error={q.error} />
      {q.isPending ? (
        <Empty>Loading…</Empty>
      ) : (
        <div className="mon-context">
          {q.data?.map((l) => (
            <div
              key={`${l.timestamp}/${l.record_id}`}
              className={
                l.record_id === log.record_id && l.timestamp === log.timestamp
                  ? "mon-context-row selected"
                  : "mon-context-row"
              }
            >
              <time>{new Date(l.timestamp).toLocaleTimeString()}</time>{" "}
              <span className={`mon-severity ${l.severity}`}>{l.severity}</span> {l.message}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

export function LogVolume({ logs, truncated }: { logs: LogRecord[]; truncated: boolean }) {
  const data = useMemo(() => {
    if (!logs.length) return [];
    const min = logs.reduce((a, l) => Math.min(a, l.timestamp), Infinity);
    const max = logs.reduce((a, l) => Math.max(a, l.timestamp), -Infinity);
    const count = Math.min(30, Math.max(1, Math.ceil((max - min) / 1000) + 1));
    const step = Math.max(1000, Math.ceil((max - min + 1) / count));
    const buckets = Array.from({ length: Math.floor((max - min) / step) + 1 }, (_, i) => ({
      timestamp: min + i * step,
      errors: 0,
      warnings: 0,
      other: 0,
    }));
    for (const l of logs) {
      const b = buckets[Math.floor((l.timestamp - min) / step)];
      if (!b) continue;
      if (l.severity === "error" || l.severity === "fatal") b.errors++;
      else if (l.severity === "warn") b.warnings++;
      else b.other++;
    }
    return buckets;
  }, [logs]);
  if (!logs.length) return null;
  return (
    <Panel
      title="Log volume"
      description={`${logs.length} loaded messages${truncated ? "; load more to include older messages" : ""}`}
    >
      <div className="mon-log-volume">
        <ResponsiveContainer width="100%" height="100%">
          <BarChart data={data}>
            <XAxis
              dataKey="timestamp"
              tickFormatter={(v: number) =>
                new Date(v).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
              }
              stroke="var(--muted-foreground)"
              fontSize={11}
              minTickGap={35}
            />
            <YAxis
              allowDecimals={false}
              stroke="var(--muted-foreground)"
              fontSize={11}
              width={40}
            />
            <Tooltip
              contentStyle={{
                background: "var(--background)",
                border: "1px solid var(--border)",
              }}
              labelFormatter={(v) => new Date(Number(v)).toLocaleString()}
            />
            <Bar
              dataKey="other"
              name="Other"
              stackId="a"
              fill="var(--chart-1)"
              isAnimationActive={false}
            />
            <Bar
              dataKey="warnings"
              name="Warnings"
              stackId="a"
              fill="var(--warning)"
              isAnimationActive={false}
            />
            <Bar
              dataKey="errors"
              name="Errors"
              stackId="a"
              fill="var(--destructive)"
              isAnimationActive={false}
            />
          </BarChart>
        </ResponsiveContainer>
      </div>
    </Panel>
  );
}

const ROW_HEIGHT = 42;

export function VirtualLogs({
  logs,
  onSelect,
}: {
  logs: LogRecord[];
  onSelect: (log: LogRecord) => void;
}) {
  const [scroll, setScroll] = useState(0);
  const virtual = logs.length > 80;
  const start = virtual
    ? Math.max(0, Math.min(logs.length - 1, Math.floor(scroll / ROW_HEIGHT) - 10))
    : 0;
  const end = virtual ? Math.min(logs.length, start + 45) : logs.length;
  return (
    <div
      className="mon-logs"
      onScroll={(e) => {
        if (virtual) setScroll(e.currentTarget.scrollTop);
      }}
    >
      {start > 0 && <div style={{ height: start * ROW_HEIGHT }} />}
      {logs.slice(start, end).map((l, i) => (
        <button
          className={virtual ? "mon-log mon-log-fixed" : "mon-log"}
          key={`${l.resource.cluster_id}-${l.record_id}-${start + i}`}
          title={l.message}
          onClick={() => onSelect(l)}
        >
          <time>{new Date(l.timestamp).toLocaleTimeString()}</time>
          <span className={`mon-severity ${l.severity}`}>{l.severity}</span>
          <span className="mon-log-source">{l.resource.pod || l.resource.node}</span>
          <span className="mon-log-message">{l.message}</span>
        </button>
      ))}
      {end < logs.length && <div style={{ height: (logs.length - end) * ROW_HEIGHT }} />}
    </div>
  );
}

export function RelatedEvents({ query }: { query: Record<string, unknown> }) {
  const events = useEvents({ ...query, limit: 20 });
  const navigate = useNavigate();
  return (
    <Panel
      title="Related events"
      actions={
        <Button variant="outline" size="sm" onClick={() => void navigate({ to: "/events" })}>
          View all events
        </Button>
      }
    >
      <ErrorBox error={events.error} />
      {events.isPending ? (
        <Empty>Loading…</Empty>
      ) : (
        <Table
          columns={["Time", "Type", "Reason", "Pod", "Message"]}
          rows={(events.data?.items ?? []).map((e) => ({
            key: e.record_id,
            cells: [
              time(e.timestamp),
              <Status error={e.event_type === "Warning"}>{e.event_type}</Status>,
              e.reason,
              e.resource.pod || e.resource.node || "—",
              e.message,
            ],
          }))}
          empty="No events in the selected time range."
        />
      )}
    </Panel>
  );
}
