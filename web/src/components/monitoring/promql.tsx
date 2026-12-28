import { useState } from "react";
import {
  CartesianGrid,
  Line,
  LineChart,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";
import { Button } from "@/components/ui/button";
import { api, expandRange, formatValue, useApi, type User } from "@/lib/api";
import { Empty, ErrorBox, Panel, Table, queryFor, time, useFilters } from "./common";

interface Series {
  metric?: Record<string, string>;
  values?: [number, string][];
  value?: [number, string];
}
interface Result {
  data?: { resultType: string; result: Series[] | [number, string] };
}

const colors = [
  "var(--chart-1)",
  "var(--chart-2)",
  "var(--chart-3)",
  "var(--chart-4)",
  "var(--chart-5)",
];

export function PromQL() {
  const me = useApi<User>("/auth/me");
  const { filters } = useFilters();
  const [query, setQuery] = useState(
    'avg(pertisk_prom_metrics{metric_name="node_cpu_usage_percent"})',
  );
  const [result, setResult] = useState<Result | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  if (!me.data || me.data.scope.cluster_id || me.data.scope.namespace) return null;

  async function run() {
    setBusy(true);
    setError(null);
    try {
      const range = queryFor({ ...filters, cluster: "", namespace: "", node: "", pod: "" });
      const expanded = expandRange(range) as { from: number; to: number };
      const to = Math.min(expanded.to, Date.now());
      setResult(
        await api<Result>("/metrics/promql", {
          body: { query, from: expanded.from, to },
        }),
      );
    } catch (e) {
      setError(e);
      setResult(null);
    } finally {
      setBusy(false);
    }
  }

  const raw = result?.data?.result;
  const series: Series[] = Array.isArray(raw)
    ? result?.data?.resultType === "scalar"
      ? [{ value: raw as [number, string] }]
      : (raw as Series[])
    : [];
  const shown = series.slice(0, 10);
  const points = new Map<number, Record<string, number>>();
  shown.forEach((s, i) => {
    for (const [t, v] of s.values ?? (s.value ? [s.value] : [])) {
      const value = Number(v);
      if (!Number.isFinite(value)) continue;
      const p = points.get(t * 1000) ?? { timestamp: t * 1000 };
      p[`s${i}`] = value;
      points.set(t * 1000, p);
    }
  });
  const data = [...points.values()].sort((a, b) => a["timestamp"]! - b["timestamp"]!);
  const label = (s: Series) => {
    const entries = Object.entries(s.metric ?? {}).filter(
      ([k, v]) => k !== "__name__" && v !== "" && !(k === "labels" && v === "{}"),
    );
    const name = s.metric?.["__name__"] ?? "";
    return (
      `${name}${entries.length ? `{${entries.map(([k, v]) => `${k}="${v}"`).join(", ")}}` : ""}` ||
      "Result"
    );
  };

  return (
    <Panel
      title="PromQL explorer"
      description="Query metrics over the selected time range. Add label matchers to filter by cluster, namespace, node, or pod."
    >
      <form
        className="mon-filters mon-padding"
        onSubmit={(e) => {
          e.preventDefault();
          void run();
        }}
      >
        <input
          aria-label="PromQL query"
          required
          maxLength={4096}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          spellCheck={false}
        />
        <Button type="submit" disabled={busy}>
          {busy ? "Running…" : "Run query"}
        </Button>
      </form>
      <ErrorBox error={error} />
      {result &&
        (data.length ? (
          <>
            <div className="usage-chart">
              <ResponsiveContainer width="100%" height="100%">
                <LineChart data={data}>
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
                    tickFormatter={(v: number) => formatValue(v)}
                    stroke="var(--muted-foreground)"
                    fontSize={11}
                    width={75}
                  />
                  <Tooltip
                    contentStyle={{
                      background: "var(--background)",
                      border: "1px solid var(--border)",
                    }}
                    labelFormatter={(v) => time(Number(v))}
                  />
                  {shown.map((s, i) => (
                    <Line
                      key={i}
                      dataKey={`s${i}`}
                      name={label(s)}
                      stroke={colors[i % colors.length]}
                      dot={false}
                      isAnimationActive={false}
                    />
                  ))}
                </LineChart>
              </ResponsiveContainer>
            </div>
            <Table
              columns={["Series", "Latest value"]}
              rows={series.slice(0, 100).map((s, i) => {
                const last = s.values ? s.values[s.values.length - 1] : s.value;
                return {
                  key: String(i),
                  cells: [
                    <code className="mon-log-message">{label(s)}</code>,
                    last ? formatValue(Number(last[1])) : "—",
                  ],
                };
              })}
            />
            {series.length > 10 && (
              <div className="mon-padding mon-muted">The chart shows the first 10 series.</div>
            )}
          </>
        ) : (
          <Empty>No data matches this query.</Empty>
        ))}
    </Panel>
  );
}
