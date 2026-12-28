# Progress

Updated: 2026-12-28

Status: all planned features are implemented. Final release verification remains.

| Phase | Tasks | Status |
| --- | --- | --- |
| 1. Foundation | T01–T05 | Complete |
| 2. GreptimeDB and metadata storage | T06–T10 | Complete |
| 3. Collection | T11–T15 | Complete |
| 4. API and security | T16–T19 | Complete |
| 5. Dashboard | T20–T24 | Complete |
| 6. Alerts and custom dashboards | T25–T27 | Complete |
| 7. Deployment and release | T28–T32 | Implemented; T28, T31, and T32 await final release verification |

## Verification

- Rust workspace tests: 41 passed. Integration tests against disposable GreptimeDB instances passed, including backup and restore. Clippy passed with warnings denied.
- Frontend type checking, linting, three unit tests, and the production build passed. Linting reports only React fast-refresh warnings.
- The generated API contract matches the server.
- The local kind cluster `pertisk-monitoring` installed and upgraded the Helm chart. Both agents collected logs, hardware metrics, container metrics, and application metrics. The server collected Kubernetes resources and events and retained deleted pods.
- Agents initially used HTTP/2 fallback during one startup and automatically returned to HTTP/3. Untrusted certificates were rejected, and unauthenticated API requests returned 401.
- The browser displayed data from the kind cluster. Deleted pods could be opened and linked to their retained logs. Desktop and mobile layouts were checked.
- A short load test sent 4,000 records in 20 batches without failures, at approximately 24,700 records per second. Sample metric queries completed in under 50 ms. This short test does not establish sustained capacity.
- A backup created in the kind cluster passed verification. An earlier backup attempt during startup left the server unresponsive until Kubernetes restarted it; the server and agents recovered automatically. The cause was not reproduced by the subsequent successful backup.
- npm audit reported no known vulnerabilities after dependency updates. OSV reported remaining Rust advisories for unmaintained crates and for the Kubernetes client's OpenSSL connector; this project uses the rustls connector.

## Lab cluster deployment

- The `pertisk-monitoring` release runs in namespace `pertisk-monitoring` on `lab-ha-13900hx`, using `deploy/lab-ha-13900hx-values.yaml`. The server, GreptimeDB, and agents on all six nodes are ready.
- The dashboard is available through `pertisk-proxy` at https://monitor.13900hx.pertisk.com. The browser displays the initial administrator setup page.
- GreptimeDB stores logs from all six nodes, node metrics, container metrics mapped to pods, and Kubernetes events. Agents deliver telemetry over HTTP/3.
- Helm chart `pertisk-monitoring` 0.1.0 was published to https://charts.tools.thaidevops.co and downloaded to upgrade the lab release. The published chart defaults to the linux/amd64 lab image in `registry.tools.thaidevops.co`.

## Remaining release checks

1. Verify Helm uninstall with retained data and reinstall from the retained volumes.
2. Run a sustained load test and the full desktop and mobile browser matrix in both themes.
3. Create the initial administrator on the lab dashboard and verify authenticated dashboard views through the ingress.
4. Publish a version tag to run the multi-architecture release workflow.

## Confirmed decisions

| Decision | Choice |
| --- | --- |
| Telemetry database | GreptimeDB v1.3.3 for logs, metrics, and Kubernetes events, accessed through its HTTP SQL API |
| Admin UI | Spanline template from `../designs/spanline` |
| API transport | HTTP/3 over QUIC, with HTTPS fallback over HTTP/2 and HTTP/1.1 |
| Application metadata | redb for users, dashboards, alerts, and settings |
| Initial Kubernetes support | Standard Kubernetes on Linux |
| Initial deployment | One server and one standalone GreptimeDB instance, each with a persistent volume, plus one agent per node |
| Retention | 15 days for raw metrics, 7 days for logs, 14 days for events, 90 days for rollups |
| Authentication | Local accounts and role-based access; OIDC later |

## Blockers

None recorded.
