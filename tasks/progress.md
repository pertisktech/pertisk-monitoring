# Progress

Updated: 2026-12-28

Status: implementation in progress.

| Phase | Tasks | Status |
| --- | --- | --- |
| 1. Foundation | T01–T05 | Not started |
| 2. GreptimeDB and metadata storage | T06–T10 | Not started |
| 3. Collection | T11–T15 | Not started |
| 4. API and security | T16–T19 | Not started |
| 5. Dashboard | T20–T24 | Not started |
| 6. Alerts and custom dashboards | T25–T27 | Not started |
| 7. Deployment and release | T28–T32 | Not started |

## Next steps

1. Review the proposed architecture and defaults in [plan.md](plan.md).
2. Start T01 and T02 from [implementation.md](implementation.md).
3. Define shared contracts in T03 and build the early integration checkpoint.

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
