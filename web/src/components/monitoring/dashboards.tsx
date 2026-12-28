import { useState, type CSSProperties } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { PageHeading } from "@/components/ops/shared";
import { Button } from "@/components/ui/button";
import { api, useApi, type Dashboard, type DashboardWidget, type User } from "@/lib/api";
import {
  Empty,
  ErrorBox,
  FilterContext,
  MetricChart,
  Panel,
  useFilters,
  type ChartType,
} from "./common";
import { downloadJson } from "./explore";

const defaultMetrics = [
  "node_cpu_usage_percent",
  "node_memory_usage_percent",
  "node_disk_used_bytes",
  "node_network_receive_bytes_per_second",
];

function newWidget(metric: string, index: number): DashboardWidget {
  return {
    id: crypto.randomUUID(),
    title: "",
    type: "area",
    metric,
    aggregation: metric.endsWith("_total") ? "rate" : "avg",
    layout: { x: (index % 2) * 6, y: Math.floor(index / 2), w: 6, h: 6 },
  };
}

function widgetsOf(d: Dashboard): DashboardWidget[] {
  if (d.widgets?.length) return d.widgets;
  return d.metrics.map((m, i) => ({ ...newWidget(m, i), id: `legacy-${i}` }));
}

function editable(d: Dashboard, u?: User | null) {
  if (!u || (u.role !== "admin" && u.role !== "editor")) return false;
  if (d.owner === u.username) return true;
  return (d.visibility ?? "shared") === "shared" && (!d.owner || u.role === "admin");
}

function chartType(type: string): ChartType {
  return type === "line" || type === "bar" || type === "stat" ? type : "area";
}

function WidgetView({
  widget,
  onChange,
}: {
  widget: DashboardWidget;
  onChange?: (type: ChartType) => void;
}) {
  const context = useFilters();
  const [temporaryType, setTemporaryType] = useState<ChartType | null>(null);
  const f = widget.filters ?? {};
  const filters = {
    ...context.filters,
    ...(f.cluster_id ? { cluster: f.cluster_id } : {}),
    ...(f.namespace ? { namespace: f.namespace } : {}),
    ...(f.node ? { node: f.node } : {}),
    ...(f.pod ? { pod: f.pod } : {}),
    ...(f.from && f.to ? { from: f.from, to: f.to } : {}),
  };
  const style = {
    "--widget-width": widget.layout.w,
    "--widget-height": `${Math.max(120, widget.layout.h * 40)}px`,
  } as CSSProperties;
  return (
    <div className="mon-widget" style={style}>
      <FilterContext.Provider value={{ ...context, filters }}>
        <MetricChart
          name={widget.metric}
          title={widget.title || widget.metric}
          aggregation={widget.aggregation ?? "avg"}
          nodeLevel={widget.metric.startsWith("node_") || widget.metric.startsWith("gpu_")}
          chartType={onChange ? chartType(widget.type) : (temporaryType ?? chartType(widget.type))}
          onChartTypeChange={onChange ?? setTemporaryType}
        />
      </FilterContext.Provider>
    </div>
  );
}

function DashboardEditor({
  initial,
  available,
  user,
  onClose,
}: {
  initial: Dashboard;
  available: string[];
  user?: User | null;
  onClose: () => void;
}) {
  const client = useQueryClient();
  const [d, setD] = useState<Dashboard>(() => ({ ...initial, widgets: widgetsOf(initial) }));
  const [users, setUsers] = useState((initial.shared_with ?? []).join(", "));
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  const widgets = d.widgets ?? [];
  const canShare =
    !initial.id || initial.owner === user?.username || (!initial.owner && user?.role === "admin");

  function updateWidget(index: number, patch: Partial<DashboardWidget>) {
    setD({
      ...d,
      widgets: widgets.map((w, i) => (i === index ? { ...w, ...patch } : w)),
    });
  }

  function move(index: number, delta: number) {
    const next = [...widgets];
    const a = next[index];
    const b = next[index + delta];
    if (!a || !b) return;
    next[index] = b;
    next[index + delta] = a;
    setD({ ...d, widgets: next });
  }

  async function save() {
    setBusy(true);
    setError(null);
    try {
      let x = 0;
      let y = 0;
      const arranged = widgets.map((w) => {
        if (x + w.layout.w > 12) {
          x = 0;
          y++;
        }
        const layout = { ...w.layout, x, y };
        x += w.layout.w;
        return { ...w, layout };
      });
      const body: Dashboard = {
        ...d,
        widgets: arranged,
        metrics: Array.from(new Set(arranged.map((w) => w.metric))).slice(0, 24),
        shared_with: Array.from(
          new Set(
            users
              .split(",")
              .map((s) => s.trim())
              .filter(Boolean),
          ),
        ),
      };
      if (d.id) await api(`/dashboards/${d.id}`, { method: "PUT", body });
      else await api("/dashboards", { method: "POST", body });
      await client.invalidateQueries();
      onClose();
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }

  return (
    <Panel title={d.id ? "Edit dashboard" : "New dashboard"}>
      <form
        className="mon-form"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <ErrorBox error={error} />
        <div className="mon-form-grid">
          <label>
            Name
            <input
              required
              maxLength={200}
              value={d.name}
              onChange={(e) => setD({ ...d, name: e.target.value })}
            />
          </label>
          <label>
            Description
            <input
              maxLength={2000}
              value={d.description ?? ""}
              onChange={(e) => setD({ ...d, description: e.target.value })}
            />
          </label>
          <label>
            Visibility
            <select
              value={d.visibility ?? "shared"}
              disabled={!canShare}
              onChange={(e) => setD({ ...d, visibility: e.target.value as "shared" | "private" })}
            >
              <option value="shared">Shared with everyone</option>
              <option value="private">Private</option>
            </select>
          </label>
          {d.visibility === "private" && (
            <label>
              Share with users
              <input
                value={users}
                disabled={!canShare}
                placeholder="Comma-separated usernames"
                onChange={(e) => setUsers(e.target.value)}
              />
            </label>
          )}
        </div>
        <datalist id="dashboard-metric-options">
          {available.map((m) => (
            <option key={m} value={m} />
          ))}
        </datalist>
        {widgets.map((w, i) => (
          <fieldset key={w.id} className="mon-widget-editor">
            <legend>Widget {i + 1}</legend>
            <div className="mon-form-grid">
              <label>
                Title
                <input
                  maxLength={200}
                  value={w.title}
                  placeholder={w.metric}
                  onChange={(e) => updateWidget(i, { title: e.target.value })}
                />
              </label>
              <label>
                Metric
                <input
                  required
                  list="dashboard-metric-options"
                  value={w.metric}
                  onChange={(e) => updateWidget(i, { metric: e.target.value })}
                />
              </label>
              <label>
                Visualization
                <select
                  value={chartType(w.type)}
                  onChange={(e) => updateWidget(i, { type: e.target.value })}
                >
                  <option value="area">Area</option>
                  <option value="line">Line</option>
                  <option value="bar">Bar</option>
                  <option value="stat">Value</option>
                </select>
              </label>
              <label>
                Aggregation
                <select
                  value={w.aggregation ?? "avg"}
                  onChange={(e) =>
                    updateWidget(i, {
                      aggregation: e.target.value as NonNullable<DashboardWidget["aggregation"]>,
                    })
                  }
                >
                  <option value="avg">Average</option>
                  <option value="sum">Sum</option>
                  <option value="min">Minimum</option>
                  <option value="max">Maximum</option>
                  <option value="rate">Rate</option>
                </select>
              </label>
              <label>
                Width
                <select
                  value={w.layout.w}
                  onChange={(e) =>
                    updateWidget(i, { layout: { ...w.layout, w: Number(e.target.value) } })
                  }
                >
                  <option value={3}>Quarter</option>
                  <option value={4}>One third</option>
                  <option value={6}>Half</option>
                  <option value={8}>Two thirds</option>
                  <option value={12}>Full width</option>
                  {![3, 4, 6, 8, 12].includes(w.layout.w) && (
                    <option value={w.layout.w}>{w.layout.w}/12</option>
                  )}
                </select>
              </label>
              <label>
                Height
                <select
                  value={w.layout.h}
                  onChange={(e) =>
                    updateWidget(i, { layout: { ...w.layout, h: Number(e.target.value) } })
                  }
                >
                  <option value={4}>Small</option>
                  <option value={6}>Medium</option>
                  <option value={9}>Large</option>
                  <option value={12}>Extra large</option>
                  {![4, 6, 9, 12].includes(w.layout.h) && (
                    <option value={w.layout.h}>{w.layout.h}</option>
                  )}
                </select>
              </label>
              <label>
                Namespace filter
                <input
                  value={w.filters?.namespace ?? ""}
                  placeholder="Use global filter"
                  onChange={(e) => {
                    const filters = { ...(w.filters ?? {}) };
                    if (e.target.value) filters.namespace = e.target.value;
                    else delete filters.namespace;
                    updateWidget(i, { filters });
                  }}
                />
              </label>
            </div>
            <div className="mon-actions mt-3">
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={i === 0}
                onClick={() => move(i, -1)}
              >
                Move up
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={i === widgets.length - 1}
                onClick={() => move(i, 1)}
              >
                Move down
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={() => setD({ ...d, widgets: widgets.filter((_, j) => j !== i) })}
              >
                Remove widget
              </Button>
            </div>
          </fieldset>
        ))}
        <div className="mon-actions">
          <Button
            type="button"
            variant="outline"
            disabled={widgets.length >= 24}
            onClick={() =>
              setD({
                ...d,
                widgets: [...widgets, newWidget(defaultMetrics[0]!, widgets.length)],
              })
            }
          >
            Add widget
          </Button>
          <Button type="submit" disabled={busy}>
            {busy ? "Saving…" : "Save dashboard"}
          </Button>
          <Button type="button" variant="outline" onClick={onClose}>
            Cancel
          </Button>
        </div>
      </form>
    </Panel>
  );
}

export function Dashboards() {
  const client = useQueryClient();
  const dashboards = useApi<Dashboard[]>("/dashboards");
  const names = useApi<string[]>("/metrics/names");
  const me = useApi<User>("/auth/me");
  const [editing, setEditing] = useState<Dashboard | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  const canEdit = me.data?.role === "admin" || me.data?.role === "editor";
  const available = Array.from(new Set([...defaultMetrics, ...(names.data ?? [])])).sort();

  async function run(fn: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await fn();
      await client.invalidateQueries();
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <PageHeading
        title="Dashboards"
        description="Create private or shared views of the metrics that matter to your team."
        actions={
          canEdit && (
            <div className="mon-actions">
              <label className="mon-file-button">
                Import JSON
                <input
                  type="file"
                  accept="application/json,.json"
                  aria-label="Import dashboard JSON"
                  disabled={busy}
                  onChange={(e) => {
                    const file = e.target.files?.[0];
                    e.target.value = "";
                    if (!file) return;
                    void run(async () => {
                      if (file.size > 1024 * 1024) throw new Error("Dashboard file exceeds 1 MiB.");
                      let value: unknown;
                      try {
                        value = JSON.parse(await file.text());
                      } catch {
                        throw new Error("The selected file is not valid JSON.");
                      }
                      if (!value || typeof value !== "object" || Array.isArray(value))
                        throw new Error("The selected file does not contain a dashboard.");
                      const wrapped = value as { format?: string; dashboard?: Dashboard };
                      const d = (wrapped.format ? wrapped.dashboard : value) as
                        Partial<Dashboard> | undefined;
                      if (!d || typeof d.name !== "string" || !d.name.trim())
                        throw new Error("A dashboard needs a name.");
                      if (
                        (d.metrics !== undefined &&
                          (!Array.isArray(d.metrics) ||
                            !d.metrics.every((m) => typeof m === "string"))) ||
                        (d.widgets !== undefined && !Array.isArray(d.widgets))
                      )
                        throw new Error("The dashboard contains invalid metrics or widgets.");
                      await api("/dashboards/import", { body: value });
                    });
                  }}
                />
              </label>
              <Button
                onClick={() =>
                  setEditing({
                    id: "",
                    name: "",
                    metrics: defaultMetrics.slice(0, 2),
                    visibility: "shared",
                    widgets: defaultMetrics.slice(0, 2).map(newWidget),
                  })
                }
              >
                New dashboard
              </Button>
            </div>
          )
        }
      />
      <ErrorBox error={dashboards.error || error} />
      {editing && (
        <DashboardEditor
          key={editing.id || "new"}
          initial={editing}
          available={available}
          user={me.data ?? null}
          onClose={() => setEditing(null)}
        />
      )}
      {dashboards.isPending && <Empty>Loading…</Empty>}
      {dashboards.data?.length === 0 && !editing && (
        <Panel title="No dashboards">
          <Empty>Create a dashboard to combine metric charts.</Empty>
        </Panel>
      )}
      {dashboards.data?.map((d) => {
        const writable = editable(d, me.data);
        const widgets = widgetsOf(d);
        return (
          <section key={d.id} className="mon-section">
            <div className="mon-section-heading">
              <div>
                <h2>{d.name}</h2>
                <p className="mon-muted">
                  {d.visibility === "private" ? "Private" : "Shared"}
                  {d.owner ? ` · ${d.owner}` : ""}
                  {d.description ? ` · ${d.description}` : ""}
                </p>
              </div>
              <div className="mon-actions">
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() =>
                    void run(async () => {
                      const value = await api(`/dashboards/${d.id}/export`);
                      downloadJson(
                        `${d.name.replace(/[^a-z0-9_-]+/gi, "-").replace(/^-|-$/g, "") || "dashboard"}.json`,
                        value,
                      );
                    })
                  }
                >
                  Export JSON
                </Button>
                {writable && (
                  <Button variant="outline" size="sm" onClick={() => setEditing(d)}>
                    Edit
                  </Button>
                )}
                {canEdit && (
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={busy}
                    onClick={() =>
                      void run(() => api(`/dashboards/${d.id}/duplicate`, { method: "POST" }))
                    }
                  >
                    Duplicate
                  </Button>
                )}
                {writable && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => {
                      if (window.confirm(`Delete dashboard "${d.name}"?`))
                        void run(() => api(`/dashboards/${d.id}`, { method: "DELETE" }));
                    }}
                  >
                    Delete
                  </Button>
                )}
              </div>
            </div>
            {widgets.length ? (
              <div className="mon-widget-grid">
                {widgets.map((w, i) => (
                  <WidgetView
                    key={w.id}
                    widget={w}
                    {...(writable
                      ? {
                          onChange: (type: ChartType) =>
                            void run(() =>
                              api(`/dashboards/${d.id}`, {
                                method: "PUT",
                                body: {
                                  widgets: widgets.map((item, j) =>
                                    j === i ? { ...item, type } : item,
                                  ),
                                },
                              }),
                            ),
                        }
                      : {})}
                  />
                ))}
              </div>
            ) : (
              <Panel title="No widgets">
                <Empty>Edit this dashboard to add a widget.</Empty>
              </Panel>
            )}
          </section>
        );
      })}
    </>
  );
}
