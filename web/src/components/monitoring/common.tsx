import { createContext, useContext, useId, useRef, useState, type ReactNode } from "react";
import { useNavigate } from "@tanstack/react-router";
import {
  Area,
  Bar,
  CartesianGrid,
  ComposedChart,
  ReferenceArea,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";
import { Button } from "@/components/ui/button";
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "@/components/ui/sheet";
import { formatValue, unitFor, usePost, type MetricResult } from "@/lib/api";

export type ChartType = "area" | "line" | "bar" | "stat";

export interface Filters {
  cluster: string;
  namespace: string;
  node: string;
  pod: string;
  range: string;
  from?: number;
  to?: number;
}

export const FilterContext = createContext<{
  filters: Filters;
  setFilters: (patch: Partial<Filters>) => void;
  openLogs: (timestamp?: number) => void;
}>({
  filters: { cluster: "", namespace: "", node: "", pod: "", range: "60" },
  setFilters: () => {},
  openLogs: () => {},
});

export function useFilters() {
  return useContext(FilterContext);
}

// Keep query keys stable between renders. The request function expands relative ranges.
export function queryFor(f: Filters) {
  return {
    ...(f.cluster ? { cluster_id: f.cluster } : {}),
    ...(f.namespace ? { namespace: f.namespace } : {}),
    ...(f.node ? { node: f.node } : {}),
    ...(f.pod ? { pod: f.pod } : {}),
    ...(f.from && f.to ? { from: f.from, to: f.to } : { range_minutes: Number(f.range) }),
  };
}

export function ErrorBox({ error }: { error: unknown }) {
  if (!error) return null;
  return (
    <div className="mon-error" role="alert">
      {error instanceof Error ? error.message : String(error)}
    </div>
  );
}

export function Panel({
  title,
  description,
  actions,
  children,
}: {
  title: string;
  description?: string | undefined;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className="panel mon-panel">
      <div className="panel-heading">
        <div>
          <h2>{title}</h2>
          {description && <p>{description}</p>}
        </div>
        {actions && <div className="mon-actions">{actions}</div>}
      </div>
      {children}
    </section>
  );
}

export function Empty({
  children = "No data in the selected time range.",
}: {
  children?: ReactNode;
}) {
  return <div className="empty-state">{children}</div>;
}

export function Stat({
  label,
  value,
  detail,
}: {
  label: string;
  value: ReactNode;
  detail?: string;
}) {
  return (
    <div className="panel mon-stat">
      <span>{label}</span>
      <strong>{value}</strong>
      {detail && <small>{detail}</small>}
    </div>
  );
}

export function MetricChart({
  name,
  title,
  aggregation = "avg",
  nodeLevel = false,
  chartType,
  onChartTypeChange,
}: {
  name: string;
  title?: string;
  aggregation?: "avg" | "sum" | "max" | "min" | "rate";
  nodeLevel?: boolean;
  chartType?: ChartType;
  onChartTypeChange?: (type: ChartType) => void;
}) {
  const preferenceKey = `pertisk-chart:${typeof window === "undefined" ? "" : window.location.pathname}:${name}`;
  const [localType, setLocalType] = useState<ChartType>(() => {
    try {
      const saved = window.localStorage.getItem(preferenceKey);
      if (saved === "area" || saved === "line" || saved === "bar" || saved === "stat")
        return saved;
    } catch {
      // Browser storage may be unavailable.
    }
    return "area";
  });
  const display = chartType ?? localType;
  const { filters, setFilters, openLogs } = useFilters();
  const navigate = useNavigate();
  const [selection, setSelection] = useState<{ start: number; end: number } | null>(null);
  const dragged = useRef(false);
  const f = nodeLevel ? { ...filters, namespace: "", pod: "" } : filters;
  const q = usePost<MetricResult>("/metrics/query", { ...queryFor(f), name, aggregation });
  const id = useId().replace(/:/g, "");
  const unit = aggregation === "rate" ? "/s" : unitFor(name);
  const points = q.data?.points ?? [];
  const last = points[points.length - 1];
  return (
    <Panel
      title={title ?? name}
      description={q.data?.truncated ? "Showing the most recent 20,000 samples." : undefined}
      actions={
        <>
          <select
            className="mon-select"
            aria-label={`${title ?? name} chart type`}
            value={display}
            onChange={(e) => {
              const next = e.target.value as ChartType;
              if (onChartTypeChange) onChartTypeChange(next);
              else {
                setLocalType(next);
                try {
                  window.localStorage.setItem(preferenceKey, next);
                } catch {
                  // Keep the selection for this session if storage is unavailable.
                }
              }
            }}
          >
            <option value="area">Area</option>
            <option value="line">Line</option>
            <option value="bar">Bar</option>
            <option value="stat">Value</option>
          </select>
          <Button variant="ghost" size="sm" onClick={() => openLogs()}>
            View logs
          </Button>
        </>
      }
    >
      <ErrorBox error={q.error} />
      {q.isPending ? (
        <Empty>Loading…</Empty>
      ) : points.length ? (
        <>
          <div className="chart-summary">
            <strong>{formatValue(last?.value, unit)}</strong>
          </div>
          {display === "stat" ? (
            <div className="mon-chart-stat">
              <dl className="mon-facts">
                <dt>Minimum</dt>
                <dd>
                  {formatValue(
                    points.reduce((v, p) => Math.min(v, p.value), Infinity),
                    unit,
                  )}
                </dd>
                <dt>Average</dt>
                <dd>
                  {formatValue(points.reduce((v, p) => v + p.value, 0) / points.length, unit)}
                </dd>
                <dt>Maximum</dt>
                <dd>
                  {formatValue(
                    points.reduce((v, p) => Math.max(v, p.value), -Infinity),
                    unit,
                  )}
                </dd>
              </dl>
            </div>
          ) : (
            <div
              className="usage-chart"
              onMouseLeave={() => {
                if (selection) setSelection(null);
              }}
            >
              <ResponsiveContainer width="100%" height="100%">
                <ComposedChart
                  data={points}
                  onMouseDown={(event) => {
                    dragged.current = false;
                    if (event?.activeLabel !== undefined) {
                      const t = Number(event.activeLabel);
                      setSelection({ start: t, end: t });
                    }
                  }}
                  onMouseMove={(event) => {
                    if (selection && event?.activeLabel !== undefined) {
                      const t = Number(event.activeLabel);
                      if (t !== selection.end) {
                        dragged.current = true;
                        setSelection({ start: selection.start, end: t });
                      }
                    }
                  }}
                  onMouseUp={(event) => {
                    if (!selection) return;
                    const end =
                      event?.activeLabel !== undefined ? Number(event.activeLabel) : selection.end;
                    setSelection(null);
                    if (end !== selection.start) {
                      dragged.current = true;
                      setFilters({
                        from: Math.min(selection.start, end),
                        to: Math.max(selection.start, end),
                      });
                    }
                  }}
                  onClick={(event) => {
                    if (dragged.current) {
                      dragged.current = false;
                      return;
                    }
                    const label = event?.activeLabel;
                    if (label !== undefined) openLogs(Number(label));
                  }}
                >
                  {selection && selection.start !== selection.end && (
                    <ReferenceArea
                      x1={Math.min(selection.start, selection.end)}
                      x2={Math.max(selection.start, selection.end)}
                      fill="var(--chart-1)"
                      fillOpacity={0.2}
                    />
                  )}
                  <defs>
                    <linearGradient id={id} x1="0" y1="0" x2="0" y2="1">
                      <stop offset="0%" stopColor="var(--chart-1)" stopOpacity={0.35} />
                      <stop offset="100%" stopColor="var(--chart-1)" stopOpacity={0} />
                    </linearGradient>
                  </defs>
                  <CartesianGrid stroke="var(--border)" strokeDasharray="3 3" vertical={false} />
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
                    tickFormatter={(v: number) => formatValue(v, unit)}
                    stroke="var(--muted-foreground)"
                    fontSize={11}
                    width={75}
                  />
                  <Tooltip
                    contentStyle={{
                      background: "var(--background)",
                      border: "1px solid var(--border)",
                      borderRadius: 6,
                    }}
                    labelFormatter={(v) => new Date(Number(v)).toLocaleString()}
                    formatter={(v) => [formatValue(Number(v), unit), title ?? name]}
                  />
                  {display === "bar" ? (
                    <Bar dataKey="value" fill="var(--chart-1)" isAnimationActive={false} />
                  ) : (
                    <Area
                      type="monotone"
                      dataKey="value"
                      stroke="var(--chart-1)"
                      fill={display === "line" ? "none" : `url(#${id})`}
                      strokeWidth={2}
                      isAnimationActive={false}
                    />
                  )}
                </ComposedChart>
              </ResponsiveContainer>
            </div>
          )}
          <div className="mon-chart-hint">
            <span>Click a point to open logs, or drag to select a time range.</span>
            <button className="mon-link" onClick={() => void navigate({ to: "/events" })}>
              View events
            </button>
          </div>
        </>
      ) : (
        !q.error && <Empty />
      )}
    </Panel>
  );
}

export function Details({
  title,
  value,
  onClose,
  actions,
  children,
}: {
  title: string;
  value: unknown;
  onClose: () => void;
  actions?: ReactNode;
  children?: ReactNode;
}) {
  return (
    <Sheet
      open={value !== null && value !== undefined}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <SheetContent className="w-full sm:max-w-xl overflow-y-auto">
        <SheetTitle>{title}</SheetTitle>
        <SheetDescription className="sr-only">Detailed monitoring record</SheetDescription>
        {actions && <div className="mon-actions my-4">{actions}</div>}
        {children ?? <pre className="code-block mon-pre">{JSON.stringify(value, null, 2)}</pre>}
      </SheetContent>
    </Sheet>
  );
}

export function Table({
  columns,
  rows,
  empty = "No records found.",
}: {
  columns: string[];
  rows: { key: string; cells: ReactNode[] }[];
  empty?: string;
}) {
  if (!rows.length) return <Empty>{empty}</Empty>;
  return (
    <div className="table-scroll">
      <table className="data-table">
        <thead>
          <tr>
            {columns.map((c) => (
              <th key={c}>{c}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((r) => (
            <tr key={r.key}>
              {r.cells.map((c, i) => (
                <td key={i}>{c}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function time(ts: number) {
  return new Date(ts).toLocaleString();
}
