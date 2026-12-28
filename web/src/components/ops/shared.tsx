import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link, useNavigate, useRouterState, type LinkProps } from "@tanstack/react-router";
import type { LucideIcon } from "lucide-react";
import {
  Server,
  Boxes,
  PanelsTopLeft,
  Activity,
  LayoutDashboard,
  ListTree,
  KeyRound,
  ShieldCheck,
  Settings2,
  PanelLeftClose,
  PanelLeftOpen,
  ChevronsUpDown,
  ChevronRight,
  Bell,
  ArrowUpRight,
  Zap,
  CircleHelp,
  Search,
  X,
  Check,
  Copy,
  BarChart3,
  Cpu,
  CreditCard,
  GitBranch,
  Users,
  Globe,
  LogOut,
  Sparkles,
  Coins,
} from "lucide-react";
import { ThemeToggle } from "./theme";
import { Logo } from "@/components/brand/logo";
import { Button } from "@/components/ui/button";
import { Sheet, SheetContent, SheetTitle, SheetDescription } from "@/components/ui/sheet";
import { site } from "@/config/site";
import { api, useApi, type AlertState, type User } from "@/lib/api";
import { useQueryClient } from "@tanstack/react-query";
import { cn } from "@/lib/utils";

type NavItem = {
  to: NonNullable<LinkProps["to"]>;
  label: string;
  icon: LucideIcon;
  badge?: string;
};

const navGroups: { label: string; items: NavItem[] }[] = [
  {
    label: "Monitor",
    items: [
      { to: "/", label: "Overview", icon: LayoutDashboard },
      { to: "/nodes", label: "Nodes", icon: Server },
      { to: "/workloads", label: "Workloads & pods", icon: Boxes },
      { to: "/hardware", label: "Hardware", icon: Cpu },
      { to: "/performance", label: "Performance", icon: BarChart3 },
    ],
  },
  {
    label: "Explore",
    items: [
      { to: "/logs", label: "Log explorer", icon: ListTree },
      { to: "/events", label: "Events", icon: Activity },
      { to: "/dashboards", label: "Dashboards", icon: PanelsTopLeft },
    ],
  },
  {
    label: "Manage",
    items: [
      { to: "/alerts", label: "Alerts", icon: ShieldCheck },
      { to: "/settings", label: "Settings", icon: Settings2 },
    ],
  },
];
const nav = navGroups.flatMap((group) => group.items);

/** Closes a popover when the user presses Escape or clicks outside `ref`. */
function useDismiss(open: boolean, close: () => void) {
  const ref = useRef<HTMLDivElement>(null);
  const closeRef = useRef(close);
  closeRef.current = close;
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && closeRef.current();
    const onPointer = (e: PointerEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) closeRef.current();
    };
    document.addEventListener("keydown", onKey);
    document.addEventListener("pointerdown", onPointer);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("pointerdown", onPointer);
    };
  }, [open]);
  return ref;
}

export function OpsShell({ children }: { children: ReactNode }) {
  // null until mounted: CSS decides (icon rail on narrow screens) so the
  // server-rendered page never flashes an open drawer on phones.
  const client = useQueryClient();
  const me = useApi<User>("/auth/me");
  const unrestricted = !me.data?.scope.cluster_id && !me.data?.scope.namespace;
  const active = useApi<AlertState[]>("/alerts/active", unrestricted && !!me.data);
  const notifications = active.data ?? [];
  const username = me.data?.username ?? "";
  const initials = username.slice(0, 2).toUpperCase();
  const signOut = async () => {
    await api("/auth/logout", { method: "POST" });
    client.clear();
    window.location.assign("/auth");
  };
  const [collapsed, setCollapsed] = useState<boolean | null>(null);
  const [notice, setNotice] = useState(false);
  const [search, setSearch] = useState(false);
  const [query, setQuery] = useState("");
  const path = useRouterState({ select: (s) => s.location.pathname });
  const navigate = useNavigate();
  const noticeRef = useDismiss(notice, () => setNotice(false));
  const searchRef = useDismiss(search, () => setSearch(false));

  useEffect(() => {
    const narrow = window.matchMedia("(max-width: 900px)");
    setCollapsed(narrow.matches);
    const sync = () => setCollapsed(narrow.matches);
    narrow.addEventListener("change", sync);
    return () => narrow.removeEventListener("change", sync);
  }, []);

  // Ctrl/Cmd + K opens page search from anywhere in the workspace.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setQuery("");
        setSearch(true);
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  // Close the overlay menu after navigating on narrow screens.
  useEffect(() => {
    if (window.matchMedia("(max-width: 900px)").matches) setCollapsed(true);
  }, [path]);

  const matches = nav.filter((n) => n.label.toLowerCase().includes(query.trim().toLowerCase()));

  return (
    <div
      className={cn(
        "ops-shell",
        collapsed === null && "sidebar-auto",
        collapsed && "sidebar-collapsed",
      )}
    >
      <aside className="ops-sidebar" id="workspace-menu" aria-label="Workspace navigation">
        <div className="sidebar-brand-row">
          <Link to="/" className="brand" aria-label={`${site.name} overview`}>
            <Logo />
          </Link>
          <Button
            variant="ghost"
            size="icon"
            className="sidebar-drawer-close"
            title="Collapse sidebar"
            aria-label="Close expanded menu"
            onClick={() => setCollapsed(true)}
          >
            <PanelLeftClose />
          </Button>
        </div>
        <div className="workspace">
          <span className="workspace-icon">{site.workspace.initial}</span>
          <div className="nav-label">
            <strong>{site.workspace.name}</strong>
            <small>{site.workspace.plan}</small>
          </div>
          <ChevronsUpDown size={14} className="nav-label text-muted-foreground" />
        </div>
        {navGroups.map((group) => (
          <div className="nav-group" key={group.label}>
            <div className="nav-section nav-label">{group.label}</div>
            <nav aria-label={group.label}>
              {group.items.map((n) => (
                <Button
                  asChild
                  variant="ghost"
                  key={n.to}
                  className={cn("nav-item", path === n.to && "active")}
                  title={n.label}
                >
                  <Link
                    to={n.to}
                    aria-label={n.label}
                    aria-current={path === n.to ? "page" : undefined}
                  >
                    <n.icon size={17} />
                    <span className="nav-label">{n.label}</span>
                    {n.badge && <span className="nav-count nav-label">{n.badge}</span>}
                  </Link>
                </Button>
              ))}
            </nav>
          </div>
        ))}
        <div className="sidebar-bottom">
          <div className="profile">
            <span className="avatar">{initials}</span>
            <div className="nav-label">
              <strong>{username}</strong>
              <small>{me.data?.role}</small>
            </div>
            <Button
              variant="ghost"
              size="icon"
              className="nav-label"
              title="Sign out"
              aria-label="Sign out"
              onClick={() => void signOut()}
            >
              <LogOut />
            </Button>
          </div>
        </div>
      </aside>
      {collapsed === false && (
        <Button
          variant="ghost"
          className="sidebar-backdrop"
          aria-label="Close menu overlay"
          onClick={() => setCollapsed(true)}
        />
      )}
      <div className="ops-main">
        <header className="topbar">
          <div className="topbar-navigation">
            <Button
              variant="ghost"
              size="icon"
              className="menu-toggle"
              title={collapsed !== false ? "Expand sidebar" : "Collapse sidebar"}
              aria-label={collapsed !== false ? "Expand sidebar" : "Collapse sidebar"}
              aria-controls="workspace-menu"
              aria-expanded={collapsed === false}
              onClick={() => setCollapsed((value) => !value)}
            >
              {collapsed !== false ? <PanelLeftOpen /> : <PanelLeftClose />}
            </Button>
            <div className="breadcrumb">
              <span className="breadcrumb-root">{site.workspace.name}</span>
              <ChevronRight size={13} />
              <span>{nav.find((n) => n.to === path)?.label ?? "Not found"}</span>
            </div>
          </div>
          <div className="top-actions">
            <button
              type="button"
              className="search-trigger"
              aria-label="Search pages"
              onClick={() => {
                setQuery("");
                setSearch(true);
              }}
            >
              <Search />
              <span>Search…</span>
              <kbd>Ctrl K</kbd>
            </button>
            <span className="environment">
              <i />
              Kubernetes
            </span>
            <ThemeToggle />
            <div className="relative" ref={noticeRef}>
              <Button
                size="icon"
                variant="ghost"
                aria-label="Notifications"
                aria-expanded={notice}
                onClick={() => setNotice(!notice)}
              >
                <Bell />
                {notifications.length > 0 && <i className="notification-dot" />}
              </Button>
              {notice && (
                <div className="notification-popover" role="dialog" aria-label="Notifications">
                  <div className="popover-heading">
                    <strong>Notifications</strong>
                    <span className="subtle-badge">{notifications.length} active</span>
                  </div>
                  {notifications.map((n) => (
                    <Link key={n.rule_id} to="/alerts" onClick={() => setNotice(false)}>
                      {n.name}
                      <small>
                        {n.status} · {n.severity}
                      </small>
                    </Link>
                  ))}
                  <Link to="/alerts" className="popover-footer" onClick={() => setNotice(false)}>
                    View all incidents <ArrowUpRight size={13} />
                  </Link>
                </div>
              )}
            </div>
            <span className="avatar small" title={username}>
              {initials}
            </span>
          </div>
        </header>
        {search && (
          <div className="global-search-backdrop">
            <div className="global-search" ref={searchRef} role="dialog" aria-label="Search pages">
              <div className="global-search-input">
                <Search size={16} />
                <input
                  autoFocus
                  placeholder="Jump to a page…"
                  aria-label="Search pages"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  onKeyDown={(e) => {
                    const first = matches[0];
                    if (e.key === "Enter" && first) {
                      setSearch(false);
                      void navigate({ to: first.to });
                    }
                  }}
                />
                <Button
                  size="icon"
                  variant="ghost"
                  aria-label="Close search"
                  onClick={() => setSearch(false)}
                >
                  <X />
                </Button>
              </div>
              <div className="global-search-results">
                {matches.map((n) => (
                  <Link key={n.to} to={n.to} onClick={() => setSearch(false)}>
                    <n.icon size={15} />
                    {n.label}
                    <ChevronRight size={14} />
                  </Link>
                ))}
                {!matches.length && <p>No pages match “{query}”.</p>}
              </div>
            </div>
          </div>
        )}
        <main className="page-content">{children}</main>
        <footer className="page-footer">
          <span>
            <i className="status-dot" /> Pertisk Monitoring
          </span>
          <span>
            {site.name} <span className="font-mono">v{site.version}</span>
          </span>
        </footer>
      </div>
    </div>
  );
}

export function PageHeading({
  title,
  description,
  actions,
}: {
  title: string;
  description: string;
  actions?: ReactNode;
}) {
  return (
    <div className="page-heading">
      <div>
        <h1>{title}</h1>
        <p>{description}</p>
      </div>
      {actions && <div className="heading-actions">{actions}</div>}
    </div>
  );
}

export function Status({ children, error = false }: { children: ReactNode; error?: boolean }) {
  return (
    <span className={cn("status-badge", error && "error")}>
      <i />
      {children}
    </span>
  );
}
