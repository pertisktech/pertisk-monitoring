import {
  StrictMode,
  useCallback,
  useEffect,
  useState,
  type FormEvent,
  type ReactNode,
} from "react";
import { createRoot } from "react-dom/client";
import {
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { QueryClient, QueryClientProvider, useQuery, useQueryClient } from "@tanstack/react-query";
import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "./styles.css";
import {
  api,
  getRefreshSeconds,
  setRefreshSeconds,
  useApi,
  useRefreshSeconds,
  type KubeResource,
  type SystemInfo,
  type User,
} from "@/lib/api";
import { Logo } from "@/components/brand/logo";
import { OpsShell, PageHeading } from "@/components/ops/shared";
import { ThemeProvider } from "@/components/ops/theme";
import { Button } from "@/components/ui/button";
import { ErrorBox, FilterContext, type Filters } from "@/components/monitoring/common";
import {
  Events,
  Hardware,
  Logs,
  Overview,
  Performance,
  ResourcesPage,
} from "@/components/monitoring/pages";
import { Alerts, Settings } from "@/components/monitoring/manage";
import { Dashboards } from "@/components/monitoring/dashboards";

const queryClient = new QueryClient({
  defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } },
});

function readFilters(): Filters {
  const p = new URLSearchParams(window.location.search);
  const range = p.get("range") ?? "60";
  const from = Number(p.get("from"));
  const to = Number(p.get("to"));
  return {
    cluster: p.get("cluster") ?? "",
    namespace: p.get("namespace") ?? "",
    node: p.get("node") ?? "",
    pod: p.get("pod") ?? "",
    range: ["15", "60", "360", "1440", "10080", "43200", "129600"].includes(range) ? range : "60",
    ...(from > 0 && to >= from ? { from, to } : {}),
  };
}

function filterSearch(f: Filters): string {
  const p = new URLSearchParams();
  for (const key of ["cluster", "namespace", "node", "pod"] as const) {
    if (f[key]) p.set(key, f[key]);
  }
  if (f.range !== "60") p.set("range", f.range);
  if (f.from && f.to) {
    p.set("from", String(f.from));
    p.set("to", String(f.to));
  }
  if (getRefreshSeconds() !== 5) p.set("refresh", String(getRefreshSeconds()));
  return p.toString();
}

let currentFilters = readFilters();

function Login({ setup }: { setup: boolean }) {
  const client = useQueryClient();
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  async function submit(e: FormEvent<HTMLFormElement>) {
    e.preventDefault();
    const d = new FormData(e.currentTarget);
    setBusy(true);
    setError(null);
    try {
      await api(setup ? "/auth/setup" : "/auth/login", {
        body: {
          username: String(d.get("username")),
          password: String(d.get("password")),
          ...(setup ? { setup_token: String(d.get("setup_token")) } : {}),
        },
      });
      await client.invalidateQueries();
      if (window.location.pathname === "/auth") await router.navigate({ to: "/" });
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }
  return (
    <main className="auth-main">
      <div className="auth-intro">
        <Logo />
        <h1>{setup ? "Set up your workspace." : "Welcome back."}</h1>
        <p>Monitor Kubernetes, explore logs, and track hardware and application performance.</p>
      </div>
      <div className="auth-form-wrap">
        <form className="auth-form" onSubmit={(e) => void submit(e)}>
          <h2>{setup ? "Create administrator" : "Sign in"}</h2>
          {setup && (
            <label>
              Setup token
              <input name="setup_token" type="password" required autoComplete="off" />
              <small>Read the setup token from the server's data directory.</small>
            </label>
          )}
          <label>
            Username
            <input
              name="username"
              required
              autoComplete="username"
              defaultValue={setup ? "admin" : ""}
            />
          </label>
          <label>
            Password
            <input
              name="password"
              type="password"
              required
              minLength={setup ? 12 : undefined}
              autoComplete={setup ? "new-password" : "current-password"}
            />
          </label>
          <ErrorBox error={error} />
          <Button type="submit" disabled={busy}>
            {busy ? "Please wait…" : setup ? "Create administrator" : "Sign in"}
          </Button>
        </form>
      </div>
    </main>
  );
}

function Root() {
  const client = useQueryClient();
  const status = useQuery({
    queryKey: ["auth-status"],
    queryFn: () => api<{ setup_required: boolean }>("/auth/status"),
  });
  const me = useQuery({
    queryKey: ["api", "/auth/me"],
    queryFn: () => api<User>("/auth/me"),
    retry: false,
  });
  const [filters, updateFilters] = useState<Filters>(readFilters);
  const refresh = useRefreshSeconds();

  useEffect(() => {
    const unauthorized = () => {
      client.setQueryData(["api", "/auth/me"], null);
    };
    window.addEventListener("pertisk-unauthorized", unauthorized);
    return () => window.removeEventListener("pertisk-unauthorized", unauthorized);
  }, [client]);

  useEffect(() => {
    currentFilters = filters;
    const search = filterSearch(filters);
    window.history.replaceState(
      window.history.state,
      "",
      `${window.location.pathname}${search ? `?${search}` : ""}`,
    );
  }, [filters, refresh]);

  useEffect(() => {
    const restore = () => {
      const restored = readFilters();
      currentFilters = restored;
      updateFilters(restored);
      const value = new URLSearchParams(window.location.search).get("refresh");
      setRefreshSeconds(
        value !== null && ["0", "5", "15", "30", "60"].includes(value) ? Number(value) : 5,
      );
    };
    window.addEventListener("popstate", restore, true);
    return () => window.removeEventListener("popstate", restore, true);
  }, []);

  const setFilters = useCallback((patch: Partial<Filters>) => {
    const next = { ...currentFilters, ...patch };
    currentFilters = next;
    updateFilters(next);
  }, []);

  const openLogs = useCallback(
    (timestamp?: number) => {
      if (timestamp !== undefined) {
        setFilters({ from: timestamp - 60_000, to: timestamp + 60_000 });
      }
      void router.navigate({ to: "/logs" });
    },
    [setFilters],
  );

  if (status.isPending || me.isPending) return <div className="empty-state">Loading…</div>;
  if (status.error) return <ErrorBox error={status.error} />;
  if (!me.data) return <Login setup={status.data.setup_required} />;

  return (
    <FilterContext.Provider value={{ filters, setFilters, openLogs }}>
      <OpsShell>
        <FilterBar filters={filters} setFilters={setFilters} />
        <Outlet />
      </OpsShell>
    </FilterContext.Provider>
  );
}

function FilterBar({
  filters: f,
  setFilters,
}: {
  filters: Filters;
  setFilters: (patch: Partial<Filters>) => void;
}) {
  const refresh = useRefreshSeconds();
  const clusters = useApi<string[]>("/clusters");
  const resources = useApi<KubeResource[]>("/resources/all");
  const system = useApi<SystemInfo>("/system");
  const namespaces = new Set<string>();
  const nodes = new Set<string>();
  for (const r of resources.data ?? []) {
    if (f.cluster && r.resource.cluster_id !== f.cluster) continue;
    if (r.resource.namespace) namespaces.add(r.resource.namespace);
    if (r.kind === "Namespace") namespaces.add(r.name);
    if (r.resource.node) nodes.add(r.resource.node);
  }
  for (const a of system.data?.agents ?? []) {
    if (!f.cluster || a.cluster_id === f.cluster) nodes.add(a.node);
  }
  if (f.namespace) namespaces.add(f.namespace);
  if (f.node) nodes.add(f.node);

  return (
    <div className="mon-global-filters">
      <select
        aria-label="Cluster"
        value={f.cluster}
        onChange={(e) => setFilters({ cluster: e.target.value })}
      >
        <option value="">All clusters</option>
        {clusters.data?.map((c) => (
          <option key={c}>{c}</option>
        ))}
      </select>
      <select
        aria-label="Namespace"
        value={f.namespace}
        onChange={(e) => setFilters({ namespace: e.target.value })}
      >
        <option value="">All namespaces</option>
        {[...namespaces].sort().map((n) => (
          <option key={n}>{n}</option>
        ))}
      </select>
      <select
        aria-label="Node"
        value={f.node}
        onChange={(e) => setFilters({ node: e.target.value })}
      >
        <option value="">All nodes</option>
        {[...nodes].sort().map((n) => (
          <option key={n}>{n}</option>
        ))}
      </select>
      <select
        aria-label="Time range"
        value={f.from && f.to ? "custom" : f.range}
        onChange={(e) => {
          if (e.target.value !== "custom") {
            setFilters({
              range: e.target.value,
              from: undefined,
              to: undefined,
            } as unknown as Partial<Filters>);
          }
        }}
      >
        <option value="15">Last 15 minutes</option>
        <option value="60">Last hour</option>
        <option value="360">Last 6 hours</option>
        <option value="1440">Last 24 hours</option>
        <option value="10080">Last 7 days</option>
        <option value="43200">Last 30 days</option>
        <option value="129600">Last 90 days</option>
        {f.from && f.to && <option value="custom">Selected time range</option>}
      </select>
      <select
        aria-label="Refresh interval"
        value={refresh}
        onChange={(e) => setRefreshSeconds(Number(e.target.value))}
      >
        <option value={0}>Refresh paused</option>
        <option value={5}>Refresh every 5s</option>
        <option value={15}>Refresh every 15s</option>
        <option value={30}>Refresh every 30s</option>
        <option value={60}>Refresh every 60s</option>
      </select>
      {f.pod && (
        <Button variant="outline" size="sm" onClick={() => setFilters({ pod: "" })}>
          Pod: {f.pod} ×
        </Button>
      )}
      {(f.cluster || f.namespace || f.node || f.pod || f.from) && (
        <Button
          variant="ghost"
          size="sm"
          onClick={() =>
            setFilters({
              cluster: "",
              namespace: "",
              node: "",
              pod: "",
              from: undefined,
              to: undefined,
            } as unknown as Partial<Filters>)
          }
        >
          Clear filters
        </Button>
      )}
    </div>
  );
}

const rootRoute = createRootRoute({
  component: Root,
  notFoundComponent: () => (
    <PageHeading title="Page not found" description="Choose a page from the navigation menu." />
  ),
});

const paths = [
  ["/", Overview],
  ["/nodes", () => <ResourcesPage nodes />],
  ["/workloads", () => <ResourcesPage />],
  ["/hardware", Hardware],
  ["/performance", Performance],
  ["/logs", Logs],
  ["/events", Events],
  ["/dashboards", Dashboards],
  ["/alerts", Alerts],
  ["/settings", Settings],
  ["/auth", Overview],
] as const;

const routeTree = rootRoute.addChildren(
  paths.map(([path, component]) =>
    createRoute({
      getParentRoute: () => rootRoute,
      path,
      component,
    }),
  ),
);

const router = createRouter({ routeTree });

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}

// Restore shared filters after client-side navigation.
router.subscribe("onResolved", () => {
  const search = filterSearch(currentFilters);
  if (window.location.search.replace(/^\?/, "") !== search) {
    window.history.replaceState(
      window.history.state,
      "",
      `${window.location.pathname}${search ? `?${search}` : ""}`,
    );
  }
});

function App({ children }: { children: ReactNode }) {
  return (
    <QueryClientProvider client={queryClient}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App>
      <RouterProvider router={router} />
    </App>
  </StrictMode>,
);
