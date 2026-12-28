import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { api, useApi, type User } from "@/lib/api";
import { Button } from "@/components/ui/button";
import { ErrorBox, queryFor, useFilters } from "./common";

interface SavedSearch {
  id: string;
  name: string;
  kind: string;
  owner: string;
  visibility: string;
  query: {
    cluster_id?: string | null;
    namespace?: string | null;
    node?: string | null;
    pod?: string | null;
    search?: string | null;
    severity?: string | null;
    from?: number | null;
    to?: number | null;
  };
}

export function SavedSearches({
  search,
  severity,
  onApply,
}: {
  search: string;
  severity: string;
  onApply: (search: string, severity: string) => void;
}) {
  const { filters, setFilters } = useFilters();
  const client = useQueryClient();
  const saved = useApi<SavedSearch[]>("/saved-searches");
  const me = useApi<User>("/auth/me");
  const [selected, setSelected] = useState("");
  const [saving, setSaving] = useState(false);
  const [name, setName] = useState("");
  const [shared, setShared] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  const items = (saved.data ?? []).filter((s) => s.kind === "logs");
  const current = items.find((s) => s.id === selected);
  const canShare = me.data?.role === "admin" || me.data?.role === "editor";
  const canDelete =
    !!current &&
    (current.owner === me.data?.username ||
      (me.data?.role === "admin" && current.visibility === "shared"));

  async function run(fn: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await fn();
      await client.invalidateQueries({ queryKey: ["api", "/saved-searches"] });
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="mon-filters">
      <select
        aria-label="Saved searches"
        value={selected}
        onChange={(e) => {
          const id = e.target.value;
          setSelected(id);
          const item = items.find((s) => s.id === id);
          if (!item) return;
          const q = item.query;
          setFilters({
            cluster: q.cluster_id ?? "",
            namespace: q.namespace ?? "",
            node: q.node ?? "",
            pod: q.pod ?? "",
            from: q.from ?? undefined,
            to: q.to ?? undefined,
          } as Parameters<typeof setFilters>[0]);
          onApply(q.search ?? "", q.severity ?? "");
        }}
      >
        <option value="">Saved searches</option>
        {items.map((s) => (
          <option key={s.id} value={s.id}>
            {s.name}
            {s.visibility === "shared" ? " (shared)" : ""}
          </option>
        ))}
      </select>
      <Button variant="outline" onClick={() => setSaving(!saving)}>
        Save search
      </Button>
      {canDelete && (
        <Button
          variant="ghost"
          disabled={busy}
          onClick={() => {
            if (current && window.confirm(`Delete saved search "${current.name}"?`))
              void run(async () => {
                await api(`/saved-searches/${current.id}`, { method: "DELETE" });
                setSelected("");
              });
          }}
        >
          Delete saved search
        </Button>
      )}
      {saving && (
        <form
          className="mon-actions"
          onSubmit={(e) => {
            e.preventDefault();
            void run(async () => {
              const range = queryFor(filters);
              const { range_minutes: _relative, ...query } = range as typeof range & {
                range_minutes?: number;
              };
              const result = await api<SavedSearch>("/saved-searches", {
                body: {
                  name,
                  kind: "logs",
                  visibility: shared ? "shared" : "private",
                  query: {
                    ...query,
                    ...(search ? { search } : {}),
                    ...(severity ? { severity } : {}),
                  },
                },
              });
              setSelected(result.id);
              setSaving(false);
              setName("");
              setShared(false);
              onApply(search, severity);
            });
          }}
        >
          <input
            aria-label="Saved search name"
            placeholder="Search name"
            required
            maxLength={200}
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
          {canShare && (
            <label className="mon-actions">
              <input
                type="checkbox"
                style={{ flex: "none", minWidth: 0 }}
                checked={shared}
                onChange={(e) => setShared(e.target.checked)}
              />
              Share with everyone
            </label>
          )}
          <Button type="submit" disabled={busy || !name.trim()}>
            Save
          </Button>
        </form>
      )}
      <ErrorBox error={error || saved.error} />
    </div>
  );
}
