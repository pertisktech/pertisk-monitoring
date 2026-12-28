import type * as Generated from "./generated-api";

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

// The server serializes defaulted fields in every response.
type ResponseData<T> = { [K in keyof T]-?: Exclude<T[K], undefined> };

export type Resource = ResponseData<Generated.Resource>;
export type KubeResource = Omit<ResponseData<Generated.ResourceRecord>, "resource" | "details"> & {
  resource: Resource;
  details: Record<string, unknown>;
};
export type LogRecord = Omit<
  ResponseData<Generated.LogRecord>,
  "resource" | "observed_timestamp"
> & {
  resource: Resource;
  observed_timestamp?: number;
};
export type MetricRecord = Omit<
  ResponseData<Generated.MetricRecord>,
  "resource" | "metric_type"
> & {
  resource: Resource;
  metric_type?: Generated.MetricRecord["metric_type"];
};
export type EventRecord = Omit<ResponseData<Generated.EventRecord>, "resource"> & {
  resource: Resource;
};
export type Cursor = Generated.Cursor;
export type MetricResult = Omit<Generated.MetricResult, "latest"> & { latest: MetricRecord[] };
export type User = Omit<Generated.User, "scope"> & {
  scope: { [K in keyof Generated.Scope]-?: Exclude<Generated.Scope[K], undefined> };
};
export type AlertRule = Omit<ResponseData<Generated.AlertRule>, "id" | "operator" | "channels"> & {
  id?: string;
  operator: string;
  channels?: Generated.AlertRule["channels"];
};
export type AlertState = Omit<Generated.AlertState, "notified" | "status"> & { status: string };

export interface Page<T> {
  items: T[];
  next_cursor: Cursor | null;
}
export interface DashboardWidget {
  id: string;
  title: string;
  type: string;
  metric: string;
  aggregation?: "avg" | "sum" | "max" | "min" | "rate" | null;
  layout: { x: number; y: number; w: number; h: number };
  filters?: {
    cluster_id?: string | null;
    namespace?: string | null;
    node?: string | null;
    pod?: string | null;
    from?: number | null;
    to?: number | null;
    [key: string]: unknown;
  } | null;
}

export interface Dashboard {
  id: string;
  name: string;
  metrics: string[];
  description?: string;
  visibility?: "shared" | "private";
  owner?: string | null;
  shared_with?: string[];
  widgets?: DashboardWidget[];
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
