import { useQuery } from "@tanstack/react-query";
import { useSyncExternalStore } from "react";

const refreshListeners = new Set<() => void>();

function initialRefresh(): number {
  if (typeof window === "undefined") return 5;
  const value = new URLSearchParams(window.location.search).get("refresh");
  return value !== null && ["0", "5", "15", "30", "60"].includes(value) ? Number(value) : 5;
}

let refreshSeconds = initialRefresh();

export function getRefreshSeconds() {
  return refreshSeconds;
}

export function setRefreshSeconds(seconds: number) {
  refreshSeconds = seconds;
  refreshListeners.forEach((listener) => listener());
}

export function useRefreshSeconds() {
  return useSyncExternalStore(
    (listener) => {
      refreshListeners.add(listener);
      return () => {
        refreshListeners.delete(listener);
      };
    },
    getRefreshSeconds,
    () => 5,
  );
}

export function useRefreshInterval(): number | false {
  const seconds = useRefreshSeconds();
  return seconds === 0 ? false : seconds * 1000;
}

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

export async function api<T>(
  path: string,
  options: { method?: string; body?: unknown } = {},
): Promise<T> {
  const response = await fetch(`/api/v1${path}`, {
    method: options.method ?? (options.body === undefined ? "GET" : "POST"),
    credentials: "same-origin",
    headers: {
      "Content-Type": "application/json",
      "X-Pertisk-CSRF": "1",
    },
    ...(options.body === undefined ? {} : { body: JSON.stringify(expandRange(options.body)) }),
  });
  const data = await response.json().catch(() => ({}));
  if (!response.ok) {
    if (response.status === 401 && !path.startsWith("/auth/")) {
      window.dispatchEvent(new Event("pertisk-unauthorized"));
    }
    throw new ApiError(response.status, data.message ?? `Request failed (${response.status})`);
  }
  return data as T;
}

export function expandRange(body: unknown): unknown {
  if (body && typeof body === "object" && "range_minutes" in body) {
    const { range_minutes, ...rest } = body as Record<string, unknown>;
    const now = Date.now();
    const to = now + 60_000;
    const from = Math.max(now - Number(range_minutes) * 60_000, to - 90 * 24 * 3600_000);
    return { ...rest, from, to };
  }
  return body;
}

export function useApi<T>(path: string, enabled = true) {
  const refetchInterval = useRefreshInterval();
  return useQuery<T, Error>({
    queryKey: ["api", path],
    queryFn: () => api<T>(path),
    enabled,
    refetchInterval,
  });
}

export function usePost<T>(path: string, body: unknown, enabled = true) {
  const refetchInterval = useRefreshInterval();
  return useQuery<T, Error>({
    queryKey: ["api", path, body],
    queryFn: () => api<T>(path, { body }),
    enabled,
    refetchInterval,
  });
}

export interface Resource {
  cluster_id: string;
  node: string;
  namespace: string;
  workload_kind: string;
  workload_name: string;
  pod: string;
  pod_uid: string;
  container: string;
  labels: Record<string, string>;
}
export interface KubeResource {
  kind: string;
  uid: string;
  name: string;
  resource: Resource;
  status: string;
  details: Record<string, unknown>;
}
export interface LogRecord {
  timestamp: number;
  record_id: string;
  resource: Resource;
  severity: string;
  stream: string;
  message: string;
  attributes: Record<string, unknown>;
  trace_id: string;
}
export interface MetricRecord {
  timestamp: number;
  record_id: string;
  resource: Resource;
  name: string;
  value: number;
  labels: Record<string, string>;
}
export interface EventRecord {
  timestamp: number;
  record_id: string;
  resource: Resource;
  event_type: string;
  reason: string;
  message: string;
  count: number;
}
export interface Cursor {
  timestamp: number;
  record_id: string;
}
export interface Page<T> {
  items: T[];
  next_cursor: Cursor | null;
}
export interface MetricResult {
  points: { timestamp: number; value: number }[];
  latest: MetricRecord[];
  truncated: boolean;
}
export interface User {
  username: string;
  role: "admin" | "editor" | "viewer";
  scope: { cluster_id: string | null; namespace: string | null };
}
export interface AlertRule {
  id?: string;
  name: string;
  kind: "metric" | "logs" | "agent";
  metric: string;
  operator: string;
  threshold: number;
  window_seconds: number;
  for_seconds: number;
  severity: string;
  enabled: boolean;
  namespace: string | null;
  silenced_until: number | null;
}
export interface AlertState {
  rule_id: string;
  name: string;
  status: string;
  severity: string;
  value: number | null;
  since: number;
  updated: number;
}
export interface Dashboard {
  id: string;
  name: string;
  metrics: string[];
}
export interface SystemInfo {
  version: string;
  database: string;
  http3: boolean;
  agents: {
    cluster_id: string;
    node: string;
    version: string;
    timestamp: number;
    dropped: number;
    queued: number;
  }[];
  retention?: { logs_days: number; metrics_days: number; events_days: number };
  ingested_records?: number;
  kubernetes?: { connected: boolean; disabled?: boolean; error?: string };
  audit?: { timestamp: number; user: string; action: string }[];
}

export function formatValue(value: number | null | undefined, unit = ""): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  if (unit === "bytes" || unit === "bytes/s") {
    const units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let i = 0;
    let n = value;
    while (Math.abs(n) >= 1024 && i < units.length - 1) {
      n /= 1024;
      i++;
    }
    return `${n.toFixed(i === 0 ? 0 : 1)} ${units[i]}${unit === "bytes/s" ? "/s" : ""}`;
  }
  const n =
    Math.abs(value) >= 100
      ? value.toFixed(0)
      : value.toFixed(Math.abs(value) < 10 && value !== 0 ? 2 : 1);
  return `${n}${unit}`;
}

export function unitFor(name: string): string {
  if (name.endsWith("_percent")) return "%";
  if (name.endsWith("_bytes_per_second")) return "bytes/s";
  if (name.endsWith("_bytes")) return "bytes";
  if (name.endsWith("_celsius")) return " °C";
  return "";
}
