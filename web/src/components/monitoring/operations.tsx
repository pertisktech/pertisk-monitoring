import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Status } from "@/components/ops/shared";
import { Button } from "@/components/ui/button";
import { api, formatValue, useApi, type AlertRule, type User } from "@/lib/api";
import { Empty, ErrorBox, Panel, Stat, Table, time } from "./common";

function useRun() {
  const client = useQueryClient();
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  async function run(fn: () => Promise<string | void>) {
    setBusy(true);
    setError(null);
    setMessage("");
    try {
      const result = await fn();
      if (result) setMessage(result);
      await client.invalidateQueries();
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }
  return { run, error, busy, message };
}

interface Volume {
  path: string;
  available: boolean;
  total_bytes: number | null;
  free_bytes: number | null;
  used_bytes: number | null;
  low_space: boolean;
}
interface Storage {
  server_volume: Volume;
  database_volume: Volume | null;
  database: {
    tables: { name: string; rows: number; disk_bytes: number; memory_bytes: number }[];
  } | null;
  metadata_bytes: number | null;
  backup_directory_bytes?: number;
}
interface Stats {
  uptime_seconds: number;
  database: string;
  ingestion: {
    records: number;
    records_per_second: number;
    logs: number;
    metrics: number;
    events: number;
    rejected_batches: number;
    failed_batches: number;
    expired_records: number;
  };
  http: { requests: number; errors: number; queries: number; query_duration_seconds: number };
  agents: { total: number; healthy: number; stale: number; dropped: number; queued: number };
  live_stream_dropped: number;
  notifications: { sent: number; failed: number };
  rollups: { start: number; end: number; updated: number } | null;
  rollup_failures: number;
  backup_in_progress: boolean;
}
interface Backup {
  id: string;
  created_at: number;
  completed_at: number;
  files: { name: string; bytes: number; records: number }[];
}

function duration(seconds: number) {
  const s = Math.floor(seconds);
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
}

export function SystemOperations() {
  const stats = useApi<Stats>("/system/stats");
  const storage = useApi<Storage>("/storage");
  const backups = useApi<Backup[]>("/backups");
  const action = useRun();
  const s = stats.data;
  const volumes = [
    { name: "Server", volume: storage.data?.server_volume },
    { name: "GreptimeDB", volume: storage.data?.database_volume },
  ].filter((v): v is { name: string; volume: Volume } => !!v.volume);

  return (
    <>
      <ErrorBox error={action.error} />
      {action.message && (
        <div className="mon-notice" role="status">
          {action.message}
        </div>
      )}
      <Panel
        title="System health"
        description={s ? `Server uptime ${duration(s.uptime_seconds)}` : undefined}
      >
        <ErrorBox error={stats.error} />
        {s ? (
          <div className="mon-padding">
            <div className="mon-stats">
              <Stat
                label="Ingested records"
                value={s.ingestion.records.toLocaleString()}
                detail={`${formatValue(s.ingestion.records_per_second)} records/s since startup`}
              />
              <Stat
                label="Average query time"
                value={
                  s.http.queries
                    ? `${((s.http.query_duration_seconds / s.http.queries) * 1000).toFixed(1)} ms`
                    : "—"
                }
                detail={`${s.http.queries} queries`}
              />
              <Stat
                label="Reporting agents"
                value={`${s.agents.healthy}/${s.agents.total}`}
                detail={`${s.agents.queued} queued batches`}
              />
              <Stat
                label="Dropped records"
                value={s.agents.dropped.toLocaleString()}
                detail={`${s.live_stream_dropped} live messages skipped`}
              />
            </div>
            <Table
              columns={["Measurement", "Value"]}
              rows={[
                {
                  key: "signals",
                  cells: [
                    "Ingested logs / metrics / events",
                    `${s.ingestion.logs} / ${s.ingestion.metrics} / ${s.ingestion.events}`,
                  ],
                },
                {
                  key: "failed",
                  cells: [
                    "Rejected / failed / expired",
                    `${s.ingestion.rejected_batches} batches / ${s.ingestion.failed_batches} batches / ${s.ingestion.expired_records} records`,
                  ],
                },
                {
                  key: "http",
                  cells: ["HTTP requests", `${s.http.requests} requests, ${s.http.errors} errors`],
                },
                {
                  key: "notifications",
                  cells: [
                    "Notifications",
                    `${s.notifications.sent} sent, ${s.notifications.failed} failed`,
                  ],
                },
                {
                  key: "rollups",
                  cells: [
                    "One-minute metric rollups",
                    <div className="mon-actions">
                      <span>
                        {s.rollups?.end ? `Through ${time(s.rollups.end)}` : "No rollups yet"}
                        {s.rollup_failures ? ` · ${s.rollup_failures} failures` : ""}
                      </span>
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={action.busy}
                        onClick={() =>
                          void action.run(async () => {
                            await api("/rollups", { method: "POST" });
                            return "Metric rollups updated.";
                          })
                        }
                      >
                        Run rollups
                      </Button>
                    </div>,
                  ],
                },
              ]}
            />
          </div>
        ) : (
          !stats.error && <Empty>Loading…</Empty>
        )}
      </Panel>
      <Panel title="Storage">
        <ErrorBox error={storage.error} />
        {storage.isPending ? (
          <Empty>Loading…</Empty>
        ) : (
          <>
            <Table
              columns={["Volume", "Path", "Used", "Free", "Status"]}
              rows={volumes.map(({ name, volume: v }) => ({
                key: name,
                cells: [
                  name,
                  v.path,
                  formatValue(v.used_bytes, "bytes"),
                  formatValue(v.free_bytes, "bytes"),
                  <Status error={!v.available || v.low_space}>
                    {!v.available ? "Unavailable" : v.low_space ? "Low space" : "Healthy"}
                  </Status>,
                ],
              }))}
            />
            {storage.data && !storage.data.database_volume && (
              <div className="mon-padding mon-muted">
                Set PERTISK_GREPTIME_DATA_DIR or PERTISK_GREPTIME_DISK_URL to monitor the database
                volume.
              </div>
            )}
            <Table
              columns={["Table", "Rows", "Disk", "Memory"]}
              rows={(storage.data?.database?.tables ?? []).map((t) => ({
                key: t.name,
                cells: [
                  t.name,
                  t.rows.toLocaleString(),
                  formatValue(t.disk_bytes, "bytes"),
                  formatValue(t.memory_bytes, "bytes"),
                ],
              }))}
              empty="Database storage statistics are unavailable."
            />
            {storage.data && (
              <div className="mon-padding mon-muted">
                Metadata {formatValue(storage.data.metadata_bytes, "bytes")} · Backups{" "}
                {formatValue(storage.data.backup_directory_bytes, "bytes")}
              </div>
            )}
          </>
        )}
      </Panel>
      <Panel
        title="Backups"
        description="Backups include telemetry and application metadata and briefly pause writes."
        actions={
          <Button
            size="sm"
            disabled={action.busy || !!s?.backup_in_progress}
            onClick={() =>
              void action.run(async () => {
                const b = await api<Backup>("/backups", { method: "POST" });
                return `Backup ${b.id} created.`;
              })
            }
          >
            {s?.backup_in_progress ? "Backup in progress…" : "Create backup"}
          </Button>
        }
      >
        <ErrorBox error={backups.error} />
        {backups.isPending ? (
          <Empty>Loading…</Empty>
        ) : (
          <Table
            columns={["Backup", "Created", "Size", "Records", ""]}
            rows={[...(backups.data ?? [])]
              .sort((a, b) => b.created_at - a.created_at)
              .map((b) => ({
                key: b.id,
                cells: [
                  <code>{b.id}</code>,
                  time(b.created_at),
                  formatValue(
                    b.files.reduce((n, f) => n + f.bytes, 0),
                    "bytes",
                  ),
                  b.files.reduce((n, f) => n + f.records, 0).toLocaleString(),
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={action.busy}
                    onClick={() =>
                      void action.run(async () => {
                        const r = await api<{ valid: boolean; error?: string }>(
                          `/backups/${encodeURIComponent(b.id)}/verify`,
                          { method: "POST" },
                        );
                        if (!r.valid)
                          throw new Error(`Backup verification failed: ${r.error ?? b.id}`);
                        return `Backup ${b.id} verified.`;
                      })
                    }
                  >
                    Verify
                  </Button>,
                ],
              }))}
            empty="No backups yet."
          />
        )}
      </Panel>
    </>
  );
}

interface Silence {
  id: string;
  rule_id: string | null;
  namespace: string | null;
  severity: string | null;
  starts_at: number;
  ends_at: number;
  comment: string;
  created_by: string;
}

export function AlertNotifications() {
  const me = useApi<User>("/auth/me");
  const admin = me.data?.role === "admin";
  const unrestricted = !!me.data && !me.data.scope.cluster_id && !me.data.scope.namespace;
  const silences = useApi<Silence[]>("/silences", unrestricted);
  const rules = useApi<AlertRule[]>("/alerts", unrestricted);
  const channels = useApi<{ name: string; configured: boolean }[]>(
    "/notifications/channels",
    admin,
  );
  const history = useApi<
    {
      timestamp: number;
      alert_name: string;
      status: string;
      channel: string;
      success: boolean;
      attempts: number;
      error: string | null;
    }[]
  >("/notifications/history", admin);
  const [creating, setCreating] = useState(false);
  const action = useRun();
  if (!unrestricted) return null;

  return (
    <>
      <ErrorBox error={action.error} />
      {action.message && (
        <div className="mon-notice" role="status">
          {action.message}
        </div>
      )}
      <Panel
        title="Silences"
        description="Suppress notifications for matching alerts during maintenance."
        actions={
          admin && (
            <Button size="sm" variant="outline" onClick={() => setCreating(!creating)}>
              New silence
            </Button>
          )
        }
      >
        <ErrorBox error={silences.error} />
        {creating && (
          <form
            className="mon-form mon-form-grid"
            onSubmit={(e) => {
              e.preventDefault();
              const d = new FormData(e.currentTarget);
              const now = Date.now();
              void action.run(async () => {
                await api("/silences", {
                  body: {
                    rule_id: String(d.get("rule") || "") || null,
                    namespace: String(d.get("namespace") || "") || null,
                    severity: String(d.get("severity") || "") || null,
                    starts_at: now,
                    ends_at: now + Number(d.get("minutes")) * 60_000,
                    comment: String(d.get("comment") || ""),
                  },
                });
                setCreating(false);
              });
            }}
          >
            <label>
              Alert rule
              <select name="rule" defaultValue="">
                <option value="">All rules</option>
                {rules.data?.map((r) => (
                  <option key={r.id} value={r.id}>
                    {r.name}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Namespace
              <input name="namespace" placeholder="All namespaces" />
            </label>
            <label>
              Severity
              <select name="severity" defaultValue="">
                <option value="">All severities</option>
                <option>warning</option>
                <option>critical</option>
                <option>info</option>
              </select>
            </label>
            <label>
              Duration (minutes)
              <input name="minutes" type="number" min={1} max={525600} required defaultValue={60} />
            </label>
            <label>
              Comment
              <input name="comment" maxLength={1000} />
            </label>
            <div className="mon-actions">
              <Button type="submit" disabled={action.busy}>
                Create silence
              </Button>
              <Button type="button" variant="outline" onClick={() => setCreating(false)}>
                Cancel
              </Button>
            </div>
          </form>
        )}
        <Table
          columns={["Matches", "Starts", "Ends", "Comment", ""]}
          rows={(silences.data ?? []).map((s) => ({
            key: s.id,
            cells: [
              [
                s.rule_id
                  ? (rules.data?.find((r) => r.id === s.rule_id)?.name ?? s.rule_id)
                  : "All rules",
                s.namespace,
                s.severity,
              ]
                .filter(Boolean)
                .join(" · "),
              time(s.starts_at),
              s.ends_at <= Date.now() ? `Expired ${time(s.ends_at)}` : time(s.ends_at),
              s.comment || "—",
              admin && (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={action.busy}
                  onClick={() =>
                    void action.run(async () => {
                      await api(`/silences/${s.id}`, { method: "DELETE" });
                    })
                  }
                >
                  Remove
                </Button>
              ),
            ],
          }))}
          empty="No silences configured."
        />
      </Panel>
      {admin && (
        <>
          <Panel
            title="Notification channels"
            description="Configure webhook, Slack, and email notifications on the server."
          >
            <ErrorBox error={channels.error} />
            <Table
              columns={["Channel", "Status", ""]}
              rows={(channels.data ?? []).map((c) => ({
                key: c.name,
                cells: [
                  c.name === "email" ? "Email" : c.name === "slack" ? "Slack" : "Webhook",
                  c.configured ? "Configured" : "Not configured",
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={!c.configured || action.busy}
                    onClick={() =>
                      void action.run(async () => {
                        const r = await api<{ success: boolean; error: string | null }>(
                          "/notifications/test",
                          { body: { channel: c.name } },
                        );
                        if (!r.success) throw new Error(r.error ?? "Test notification failed.");
                        return `Test notification sent to ${c.name}.`;
                      })
                    }
                  >
                    Send test
                  </Button>,
                ],
              }))}
            />
          </Panel>
          <Panel title="Notification history">
            <ErrorBox error={history.error} />
            <Table
              columns={["Time", "Alert", "Channel", "Delivery", "Attempts"]}
              rows={(history.data ?? []).slice(0, 50).map((n, i) => ({
                key: `${n.timestamp}-${i}`,
                cells: [
                  time(n.timestamp),
                  `${n.alert_name} (${n.status})`,
                  n.channel,
                  <Status error={!n.success}>{n.success ? "Sent" : (n.error ?? "Failed")}</Status>,
                  n.attempts,
                ],
              }))}
              empty="No notifications sent yet."
            />
          </Panel>
        </>
      )}
    </>
  );
}
