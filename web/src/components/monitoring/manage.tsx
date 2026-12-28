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
  type SystemInfo,
  type User,
} from "@/lib/api";
import { ErrorBox, Panel, Table, time } from "./common";
import { AlertNotifications, SystemOperations } from "./operations";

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
      <AlertNotifications />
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
          <SystemOperations />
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
