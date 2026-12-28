import { useState, type FormEvent } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { PageHeading, Status } from "@/components/ops/shared";
import { Button } from "@/components/ui/button";
import {
  api,
  formatValue,
  useApi,
  type AlertRule,
  type AlertState,
  type Dashboard,
  type SystemInfo,
  type User,
} from "@/lib/api";
import { Empty, ErrorBox, MetricChart, Panel, Table, time } from "./common";
import { downloadJson } from "./explore";

function useAction() {
  const client = useQueryClient();
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  async function run(fn: () => Promise<unknown>) {
    setError(null);
    setBusy(true);
    try {
      await fn();
      await client.invalidateQueries();
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }
  return { run, error, busy };
}

const defaultMetrics = [
  "node_cpu_usage_percent",
  "node_memory_usage_percent",
  "node_disk_used_bytes",
  "node_network_receive_bytes_per_second",
];

export function Dashboards() {
  const dashboards = useApi<Dashboard[]>("/dashboards");
  const names = useApi<string[]>("/metrics/names");
  const me = useApi<User>("/auth/me");
  const [editing, setEditing] = useState<Dashboard | null>(null);
  const action = useAction();
  const canEdit = me.data?.role === "admin" || me.data?.role === "editor";
  const available = Array.from(
    new Set([...defaultMetrics, ...(names.data ?? []), ...(editing?.metrics ?? [])]),
  ).sort();

  return (
    <>
      <PageHeading
        title="Dashboards"
        description="Create shared views of the metrics that matter to your team."
        actions={
          canEdit && (
            <div className="mon-actions">
              <label className="mon-file-button">
                Import JSON
                <input
                  type="file"
                  accept="application/json,.json"
                  aria-label="Import dashboard JSON"
                  disabled={action.busy}
                  onChange={(e) => {
                    const file = e.target.files?.[0];
                    e.target.value = "";
                    if (!file) return;
                    void action.run(async () => {
                      if (file.size > 1024 * 1024) throw new Error("Dashboard file exceeds 1 MiB.");
                      let value: unknown;
                      try {
                        value = JSON.parse(await file.text());
                      } catch {
                        throw new Error("The selected file is not valid JSON.");
                      }
                      const d = value as Partial<Dashboard> | null;
                      if (
                        !d ||
                        typeof d !== "object" ||
                        typeof d.name !== "string" ||
                        !d.name.trim() ||
                        d.name.length > 200 ||
                        !Array.isArray(d.metrics) ||
                        d.metrics.length > 24 ||
                        !d.metrics.every((m) => typeof m === "string" && m.length > 0)
                      ) {
                        throw new Error(
                          "A dashboard needs a name and a list of at most 24 metric names.",
                        );
                      }
                      await api("/dashboards", {
                        method: "POST",
                        body: { ...d, id: "", metrics: Array.from(new Set(d.metrics)) },
                      });
                    });
                  }}
                />
              </label>
              <Button
                onClick={() =>
                  setEditing({ id: "", name: "", metrics: defaultMetrics.slice(0, 2) })
                }
              >
                New dashboard
              </Button>
            </div>
          )
        }
      />
      <ErrorBox error={dashboards.error || action.error} />
      {editing && (
        <Panel title={editing.id ? "Edit dashboard" : "New dashboard"}>
          <form
            className="mon-form"
            onSubmit={(e) => {
              e.preventDefault();
              void action.run(async () => {
                if (editing.id) {
                  await api(`/dashboards/${editing.id}`, { method: "PUT", body: editing });
                } else {
                  await api("/dashboards", { method: "POST", body: editing });
                }
                setEditing(null);
              });
            }}
          >
            <label>
              Name
              <input
                required
                maxLength={200}
                value={editing.name}
                onChange={(e) => setEditing({ ...editing, name: e.target.value })}
              />
            </label>
            <fieldset>
              <legend>Metrics</legend>
              <div className="mon-checks">
                {available.map((name) => (
                  <label key={name}>
                    <input
                      type="checkbox"
                      checked={editing.metrics.includes(name)}
                      onChange={(e) =>
                        setEditing({
                          ...editing,
                          metrics: e.target.checked
                            ? [...editing.metrics, name]
                            : editing.metrics.filter((m) => m !== name),
                        })
                      }
                    />
                    {name}
                  </label>
                ))}
              </div>
            </fieldset>
            <div className="mon-actions">
              <Button type="submit" disabled={action.busy}>
                Save dashboard
              </Button>
              <Button type="button" variant="outline" onClick={() => setEditing(null)}>
                Cancel
              </Button>
            </div>
          </form>
        </Panel>
      )}
      {dashboards.isPending && <Empty>Loading…</Empty>}
      {dashboards.data?.length === 0 && !editing && (
        <Panel title="No dashboards">
          <Empty>Create a dashboard to combine metric charts.</Empty>
        </Panel>
      )}
      {dashboards.data?.map((d) => (
        <section key={d.id} className="mon-section">
          <div className="mon-section-heading">
            <h2>{d.name}</h2>
            <div className="mon-actions">
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  const { id: _id, ...rest } = d;
                  downloadJson(
                    `${d.name.replace(/[^a-z0-9_-]+/gi, "-").replace(/^-|-$/g, "") || "dashboard"}.json`,
                    rest,
                  );
                }}
              >
                Export JSON
              </Button>
              {canEdit && (
                <>
                  <Button variant="outline" size="sm" onClick={() => setEditing(d)}>
                    Edit
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={action.busy}
                    onClick={() =>
                      void action.run(() =>
                        api("/dashboards", {
                          method: "POST",
                          body: { ...d, id: "", name: `${d.name.slice(0, 193)} (copy)` },
                        }),
                      )
                    }
                  >
                    Duplicate
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => {
                      if (window.confirm(`Delete dashboard "${d.name}"?`))
                        void action.run(() => api(`/dashboards/${d.id}`, { method: "DELETE" }));
                    }}
                  >
                    Delete
                  </Button>
                </>
              )}
            </div>
          </div>
          <div className="mon-grid">
            {d.metrics.map((m) => (
              <MetricChart key={m} name={m} nodeLevel={m.startsWith("node_")} />
            ))}
          </div>
        </section>
      ))}
    </>
  );
}

export function Alerts() {
  const rules = useApi<AlertRule[]>("/alerts");
  const active = useApi<AlertState[]>("/alerts/active");
  const history = useApi<AlertState[]>("/alerts/history");
  const me = useApi<User>("/auth/me");
  const names = useApi<string[]>("/metrics/names");
  const [creating, setCreating] = useState(false);
  const [editingRule, setEditingRule] = useState<AlertRule | null>(null);
  const [historyStatus, setHistoryStatus] = useState("");
  const [kind, setKind] = useState<AlertRule["kind"]>("metric");
  const action = useAction();

  function submit(e: FormEvent<HTMLFormElement>) {
    e.preventDefault();
    const data = new FormData(e.currentTarget);
    const rule: AlertRule = {
      ...(editingRule ?? {}),
      name: String(data.get("name")),
      kind,
      metric: kind === "metric" ? String(data.get("metric")) : "",
      operator: String(data.get("operator")),
      threshold: Number(data.get("threshold")),
      window_seconds: Number(data.get("window")),
      for_seconds: Number(data.get("duration")),
      severity: String(data.get("severity")),
      enabled: editingRule?.enabled ?? true,
      namespace: String(data.get("namespace") || "") || null,
      silenced_until: editingRule?.silenced_until ?? null,
    };
    void action.run(async () => {
      if (editingRule?.id) {
        await api(`/alerts/${editingRule.id}`, { method: "PUT", body: rule });
      } else {
        await api("/alerts", { body: rule });
      }
      setCreating(false);
      setEditingRule(null);
    });
  }

  const update = (r: AlertRule) =>
    action.run(() => api(`/alerts/${r.id}`, { method: "PUT", body: r }));

  return (
    <>
      <PageHeading
        title="Alerts"
        description="Define alert rules and review active and resolved incidents."
        actions={
          me.data?.role === "admin" && (
            <Button
              onClick={() => {
                setEditingRule(null);
                setCreating(editingRule ? true : !creating);
              }}
            >
              New alert rule
            </Button>
          )
        }
      />
      <ErrorBox error={rules.error || action.error} />
      {creating && (
        <Panel title={editingRule ? "Edit alert rule" : "New alert rule"}>
          <form key={editingRule?.id ?? "new"} className="mon-form mon-form-grid" onSubmit={submit}>
            <label>
              Name
              <input name="name" required maxLength={200} defaultValue={editingRule?.name ?? ""} />
            </label>
            <label>
              Type
              <select value={kind} onChange={(e) => setKind(e.target.value as AlertRule["kind"])}>
                <option value="metric">Metric average</option>
                <option value="logs">Error log count</option>
                <option value="agent">Missing agents</option>
              </select>
            </label>
            {kind === "metric" && (
              <label>
                Metric
                <input
                  name="metric"
                  required
                  list="metric-options"
                  defaultValue={editingRule?.metric || "node_cpu_usage_percent"}
                />
                <datalist id="metric-options">
                  {names.data?.map((n) => (
                    <option key={n} value={n} />
                  ))}
                </datalist>
              </label>
            )}
            <label>
              Operator
              <select name="operator" defaultValue={editingRule?.operator ?? ">"}>
                <option value=">">&gt;</option>
                <option value=">=">&gt;=</option>
                <option value="<">&lt;</option>
                <option value="<=">&lt;=</option>
              </select>
            </label>
            <label>
              Threshold
              <input
                name="threshold"
                type="number"
                step="any"
                required
                defaultValue={editingRule?.threshold ?? 80}
              />
            </label>
            <label>
              Window (seconds)
              <input
                name="window"
                type="number"
                min={10}
                max={86400}
                required
                defaultValue={editingRule?.window_seconds ?? 300}
              />
            </label>
            <label>
              Duration (seconds)
              <input
                name="duration"
                type="number"
                min={0}
                max={86400}
                required
                defaultValue={editingRule?.for_seconds ?? 0}
              />
            </label>
            <label>
              Severity
              <select name="severity" defaultValue={editingRule?.severity ?? "warning"}>
                <option>warning</option>
                <option>critical</option>
                <option>info</option>
              </select>
            </label>
            <label>
              Namespace (optional)
              <input name="namespace" defaultValue={editingRule?.namespace ?? ""} />
            </label>
            <div className="mon-actions">
              <Button type="submit" disabled={action.busy}>
                {editingRule ? "Save rule" : "Create rule"}
              </Button>
              <Button
                type="button"
                variant="outline"
                onClick={() => {
                  setCreating(false);
                  setEditingRule(null);
                }}
              >
                Cancel
              </Button>
            </div>
          </form>
        </Panel>
      )}
      <Panel title="Active alerts">
        <Table
          columns={["Alert", "Status", "Severity", "Value", "Since"]}
          rows={(active.data ?? []).map((a) => ({
            key: a.rule_id,
            cells: [
              a.name,
              <Status error={a.status === "firing"}>{a.status}</Status>,
              a.severity,
              formatValue(a.value),
              time(a.since),
            ],
          }))}
          empty="No active alerts."
        />
      </Panel>
      <Panel title="Alert rules">
        <Table
          columns={["Name", "Condition", "Severity", "State", ""]}
          rows={(rules.data ?? []).map((r) => ({
            key: r.id!,
            cells: [
              r.name,
              `${r.kind === "metric" ? r.metric : r.kind === "logs" ? "error logs" : "missing agents"} ${r.operator} ${r.threshold}`,
              r.severity,
              !r.enabled
                ? "Disabled"
                : r.silenced_until && r.silenced_until > Date.now()
                  ? `Silenced until ${time(r.silenced_until)}`
                  : "Enabled",
              me.data?.role === "admin" ? (
                <div className="mon-actions">
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      setEditingRule(r);
                      setKind(r.kind);
                      setCreating(true);
                      window.scrollTo({ top: 0, behavior: "smooth" });
                    }}
                  >
                    Edit
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => void update({ ...r, enabled: !r.enabled })}
                  >
                    {r.enabled ? "Disable" : "Enable"}
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() =>
                      void update({
                        ...r,
                        silenced_until:
                          r.silenced_until && r.silenced_until > Date.now()
                            ? null
                            : Date.now() + 3600_000,
                      })
                    }
                  >
                    {r.silenced_until && r.silenced_until > Date.now() ? "Unsilence" : "Silence 1h"}
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      if (window.confirm(`Delete alert rule "${r.name}"?`))
                        void action.run(() => api(`/alerts/${r.id}`, { method: "DELETE" }));
                    }}
                  >
                    Delete
                  </Button>
                </div>
              ) : null,
            ],
          }))}
          empty="No alert rules configured."
        />
      </Panel>
      <Panel
        title="History"
        actions={
          <select
            aria-label="Alert history status"
            className="mon-select"
            value={historyStatus}
            onChange={(e) => setHistoryStatus(e.target.value)}
          >
            <option value="">All states</option>
            {["pending", "firing", "resolved"].map((status) => (
              <option key={status} value={status}>
                {status}
              </option>
            ))}
          </select>
        }
      >
        <ErrorBox error={history.error} />
        <Table
          columns={["Time", "Alert", "Status", "Value"]}
          rows={(history.data ?? [])
            .filter((a) => !historyStatus || a.status === historyStatus)
            .map((a, i) => ({
              key: `${a.rule_id}-${a.updated}-${i}`,
              cells: [time(a.updated), a.name, a.status, formatValue(a.value)],
            }))}
        />
      </Panel>
    </>
  );
}

interface Token {
  id: string;
  name: string;
  cluster_id: string;
  created: number;
}

export function Settings() {
  const me = useApi<User>("/auth/me");
  const system = useApi<SystemInfo>("/system");
  const isAdmin = me.data?.role === "admin";
  const users = useApi<User[]>("/users", isAdmin);
  const tokens = useApi<Token[]>("/tokens", isAdmin);
  const [newToken, setNewToken] = useState<string | null>(null);
  const action = useAction();

  return (
    <>
      <PageHeading
        title="Settings"
        description="Manage users, ingestion credentials, and monitoring configuration."
      />
      <ErrorBox error={system.error || action.error} />
      <Panel title="System">
        <Table
          columns={["Setting", "Value"]}
          rows={[
            {
              key: "db",
              cells: [
                "Telemetry database",
                `GreptimeDB · ${system.data?.database ?? "connecting"}`,
              ],
            },
            { key: "http3", cells: ["HTTP/3", system.data?.http3 ? "Enabled" : "Disabled"] },
            {
              key: "k8s",
              cells: [
                "Kubernetes",
                system.data?.kubernetes
                  ? system.data.kubernetes.connected
                    ? "Connected"
                    : system.data.kubernetes.disabled
                      ? "Disabled"
                      : (system.data.kubernetes.error ?? "Disconnected")
                  : "—",
              ],
            },
            ...(system.data?.retention
              ? [
                  {
                    key: "retention",
                    cells: [
                      "Retention",
                      `Logs ${system.data.retention.logs_days} days · Metrics ${system.data.retention.metrics_days} days · Events ${system.data.retention.events_days} days`,
                    ],
                  },
                ]
              : []),
            {
              key: "user",
              cells: ["Signed in as", `${me.data?.username ?? ""} (${me.data?.role ?? ""})`],
            },
          ]}
        />
      </Panel>
      {isAdmin && (
        <>
          <Panel title="Users">
            <Table
              columns={["Username", "Role", "Cluster", "Namespace", ""]}
              rows={(users.data ?? []).map((u) => ({
                key: u.username,
                cells: [
                  u.username,
                  u.role,
                  u.scope.cluster_id ?? "All",
                  u.scope.namespace ?? "All",
                  u.username !== me.data?.username && (
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => {
                        if (window.confirm(`Delete user "${u.username}"?`))
                          void action.run(() =>
                            api(`/users/${encodeURIComponent(u.username)}`, { method: "DELETE" }),
                          );
                      }}
                    >
                      Delete
                    </Button>
                  ),
                ],
              }))}
            />
            <form
              className="mon-form mon-form-grid"
              onSubmit={(e) => {
                e.preventDefault();
                const form = e.currentTarget;
                const d = new FormData(form);
                void action.run(async () => {
                  await api("/users", {
                    body: {
                      username: String(d.get("username")),
                      password: String(d.get("password")),
                      role: String(d.get("role")),
                      scope: {
                        cluster_id: String(d.get("cluster") || "") || null,
                        namespace: String(d.get("namespace") || "") || null,
                      },
                    },
                  });
                  form.reset();
                });
              }}
            >
              <label>
                Username
                <input name="username" required maxLength={64} />
              </label>
              <label>
                Password
                <input
                  name="password"
                  type="password"
                  required
                  minLength={12}
                  autoComplete="new-password"
                />
              </label>
              <label>
                Role
                <select name="role" defaultValue="viewer">
                  <option value="viewer">Viewer</option>
                  <option value="editor">Editor</option>
                  <option value="admin">Admin</option>
                </select>
              </label>
              <label>
                Cluster restriction
                <input name="cluster" placeholder="All clusters" />
              </label>
              <label>
                Namespace restriction
                <input name="namespace" placeholder="All namespaces" />
              </label>
              <div className="mon-actions">
                <Button type="submit" disabled={action.busy}>
                  Add user
                </Button>
              </div>
            </form>
          </Panel>
          <Panel title="Ingestion tokens">
            {newToken && (
              <div className="mon-notice">
                <strong>Copy this token now. It will not be shown again.</strong>
                <code className="mon-token">{newToken}</code>
                <Button size="sm" variant="outline" onClick={() => setNewToken(null)}>
                  Dismiss
                </Button>
              </div>
            )}
            <Table
              columns={["Name", "Cluster", "Created", ""]}
              rows={(tokens.data ?? []).map((t) => ({
                key: t.id,
                cells: [
                  t.name,
                  t.cluster_id,
                  time(t.created),
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      if (window.confirm(`Revoke token "${t.name}"?`))
                        void action.run(() => api(`/tokens/${t.id}`, { method: "DELETE" }));
                    }}
                  >
                    Revoke
                  </Button>,
                ],
              }))}
            />
            <form
              className="mon-form mon-form-grid"
              onSubmit={(e) => {
                e.preventDefault();
                const form = e.currentTarget;
                const d = new FormData(form);
                void action.run(async () => {
                  const result = await api<{ token: string }>("/tokens", {
                    body: { name: String(d.get("name")), cluster_id: String(d.get("cluster")) },
                  });
                  setNewToken(result.token);
                  form.reset();
                });
              }}
            >
              <label>
                Token name
                <input name="name" required />
              </label>
              <label>
                Cluster ID
                <input name="cluster" required defaultValue="default" />
              </label>
              <div className="mon-actions">
                <Button type="submit" disabled={action.busy}>
                  Create token
                </Button>
              </div>
            </form>
          </Panel>
          <Panel title="Audit log">
            <Table
              columns={["Time", "User", "Action"]}
              rows={(system.data?.audit ?? []).map((a, i) => ({
                key: String(i),
                cells: [time(a.timestamp), a.user, a.action],
              }))}
            />
          </Panel>
        </>
      )}
    </>
  );
}
