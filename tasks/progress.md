# Progress

Updated: 2026-12-28

Status: implementation in progress.

| Phase | Tasks | Status |
| --- | --- | --- |
| 1. Foundation | T01–T05 | In progress |
| 2. GreptimeDB and metadata storage | T06–T10 | In progress |
| 3. Collection | T11–T15 | In progress |
| 4. API and security | T16–T19 | In progress |
| 5. Dashboard | T20–T24 | In progress |
| 6. Alerts and custom dashboards | T25–T27 | In progress |
| 7. Deployment and release | T28–T32 | Not started |

## Current implementation

The initial end-to-end flow runs locally: the agent sends telemetry over HTTP/3, the server stores it in GreptimeDB, and the React dashboard displays it after sign-in.

Verified HTTP/3 delivery, HTTP/2 fallback, rejection of untrusted certificates, Rust tests, and frontend builds. Kubernetes collection has not yet been verified in a running cluster.

## Current work

- Collection, backend, and Helm deployment work is in progress.
- The dashboard now includes log volume, surrounding log context, resource details with related events, dashboard duplication and JSON import/export, alert editing, and configurable refresh intervals.
- A dedicated local kind cluster, `pertisk-monitoring`, is ready for deployment testing. Its kubeconfig is `.data/kind-kubeconfig`.
- `scripts/load-test.py` measures ingestion throughput.

## Next steps

1. Verify collection in a Kubernetes cluster.
2. Complete remaining collection, query, and authentication requirements in [implementation.md](implementation.md).
3. Add container images, Helm deployment, and backups.

## Confirmed decisions

| Decision | Choice |
| --- | --- |
| Telemetry database | GreptimeDB for logs, metrics, and Kubernetes events |
| Admin UI | Spanline template from `../designs/spanline` |
| API transport | HTTP/3 over QUIC, with HTTPS fallback over HTTP/2 and HTTP/1.1 |

## Decisions to confirm

| Decision | Proposed default |
| --- | --- |
| Application metadata | redb for users, dashboards, alerts, and settings |
| Initial Kubernetes support | Standard Kubernetes on Linux |
| Initial deployment | One server and one standalone GreptimeDB instance, each with a persistent volume, plus one agent per node |
| Initial cluster scope | One cluster, with cluster IDs stored for future multi-cluster support |
| Retention | 15 days for raw metrics, 7 days for logs, 14 days for events |
| Authentication | Local accounts and role-based access; OIDC later |

## Blockers

None recorded.
