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
| 7. Deployment and release | T28–T32 | Implemented; T32 awaits final release verification |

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

- `scripts/test-retention.py` passed in an isolated namespace on the local kind cluster. Uninstalling retained both volumes and both Secrets. Reinstalling restored logs, metrics, events, administrator login, and a saved search. Uninstalling with `retainData: false` removed the test data.
- Chromium passed 40 page checks across ten dashboard pages, desktop and mobile viewports, and dark and light themes. Log searches, empty search results, and theme persistence were also checked. This testing found and fixed browser login failures over HTTP/2.
- An initial three-minute load test caused GreptimeDB to exceed its 1,536 MiB memory limit. The Helm chart now sizes GreptimeDB buffers and caches to the container memory limit.
- After this change, a three-minute test on the local kind cluster (Docker with 12 CPUs and 16 GB RAM, arm64) stored 360,000 records at 2,000 records per second: 1,000 logs and 1,000 metrics per second. All 360 batches succeeded without retries, and the stored record count matched. All 176 concurrent dashboard queries succeeded, with p95 latency of 1,214.5 ms. Sampled GreptimeDB memory peaked at 843 MiB.

- Metric series identifiers are now stored during ingestion. The local kind upgrade backfilled all existing metrics. Storage integration tests on disposable GreptimeDB instances passed, including legacy metric queries, rollups, and backup and restore.
- A three-minute test targeting 30,000 records per second on the local kind cluster stored 4,374,000 records at 24,109 records per second with the server and GreptimeDB each limited to 1 CPU. GreptimeDB, limited to 1,536 MiB, was evicted because its temporary volume exceeded 128 MiB. The chart now provides 2 GiB of temporary storage.
- With the server limited to 2 CPUs and 2 GiB and GreptimeDB limited to 2 CPUs and 4 GiB, a three-minute test stored 5,352,000 records at 29,683.8 records per second: approximately 9,895 logs and 19,789 metrics per second. All 1,784 batches succeeded without retries, and stored counts matched. All 132 concurrent dashboard queries succeeded, with p95 latency of 1,563.5 ms. Neither pod restarted.
- A subsequent 30-second test with queued database reads stored 879,000 records at 28,932.2 records per second without ingestion or query failures. After restoring the default local resources, Chromium loaded the hardware and performance pages and their charts without API errors. Five additional one-hour metric queries over the accumulated load-test data succeeded on those smaller resources, but the browser check took about two minutes overall.

- Automatic metric queries now use rollups for ranges of at least 15 minutes when the total volume exceeds 100,000 samples. This also helps sparse metrics, because raw queries scan every metric in the time range. On the local kind cluster with default resources, one-hour load-test queries for average, sum, and rate completed in 39–84 ms, compared with 2.7, 3.8, and 13.0 seconds previously using raw data. Five concurrent dashboard metric queries completed in 0.7–1.4 seconds. Chromium loaded the hardware page with seven charts and the performance page with four charts without API errors; the full browser check took 17 seconds, compared with 96 seconds when only dense metrics used rollups. Of 48 metric and performance requests during that check, median latency was 693 ms and p95 was 2,583 ms. All four storage integration tests and Clippy passed.

- A Trivy filesystem scan reported no vulnerabilities in `Cargo.lock` or `web/package-lock.json`, excluding development and test dependencies.

- The Helm chart now runs a disk monitor beside GreptimeDB, so the server can stop ingestion when the separate database volume is low on space. `scripts/test-disk.py` filled disposable server and database tmpfs filesystems below the threshold and then completely. The server rejected ingestion with HTTP 503, existing logs remained readable, and ingestion recovered after freeing space. The local kind deployment displayed both volumes in the browser on desktop and mobile. Rust workspace tests and Clippy passed.

- `scripts/test-endurance.py` passed a local 15-minute endurance test using release binaries on macOS, with GreptimeDB limited to 1 CPU and 2 GiB and synchronous WAL writes enabled. It stored 1,804,495 records at 2,004.9 records per second: 599,500 logs, 1,199,000 metrics, and 5,995 events. Ingestion during the load phases required no retries. All 2,110 concurrent queries outside planned crashes succeeded; p95 latency was 216.2 ms for logs, 406.6 ms for metrics, and 44.1 ms for events. The live stream received 601,600 logs without lag. Both the HTTP/3 and HTTPS agents delivered all 952 generated log messages each, without duplicates or dropped records.
- The endurance test forcibly stopped the server, then the database, and finally both. Recovery and verification took 3.55, 3.45, and 29.36 seconds respectively. Every acknowledged batch remained without duplicates, including after replaying batches, and the administrator session and saved dashboard persisted. Metric rollups accounted for all 1,199,000 metrics. Sampled peak memory was 68.8 MiB for the server, 656.1 MiB for GreptimeDB, and 27.9 MiB for either agent. GreptimeDB memory generally increased as data accumulated.

- Firefox and WebKit each passed 40 page checks on the local kind cluster across all ten dashboard pages, desktop and mobile viewports, and dark and light themes. Log searches, empty search results, and theme persistence passed. WebKit ran on macOS. Firefox failed to launch on macOS because of a local browser startup problem, so the Firefox tests ran in the Playwright 1.58.2 Linux container.

- A 15-minute local endurance test at the maximum target ingestion rate stored 27,075,022 records at 30,068.7 records per second: 9,022,000 logs, 18,044,000 metrics, and 9,022 events. GreptimeDB was limited to 2 CPUs and 4 GiB. Ingestion during load required no retries, and all 1,251 concurrent queries outside planned crashes succeeded. Query p95 latency was 968.7 ms for logs, 1,845.9 ms for metrics, and 39.3 ms for events. Peak memory was 292.4 MiB for the server and 2,603.0 MiB for GreptimeDB. The server, database, and combined crashes recovered in 7.68, 10.09, and 45.80 seconds, retaining all acknowledged records without duplicates. Rollups accounted for all 18,044,000 metrics. The live-stream client received 8,927,707 logs and reported 98,265 lagged logs; those logs remained stored and available through historical queries.
- `scripts/test-disk.py --filesystem ext4` passed with the published 0.1.2 image using bounded ext4 filesystems stored in disk image files. Filling either the server or database filesystem caused ingestion to return HTTP 503, existing logs remained readable, and ingestion recovered after freeing space. Data and the administrator session survived forced restarts. The default tmpfs disk test also passed.

## Lab cluster deployment

- The `pertisk-monitoring` release runs in namespace `pertisk-monitoring` on `lab-ha-13900hx`, using `deploy/lab-ha-13900hx-values.yaml`. The server, GreptimeDB, and agents on all six nodes are ready.
- The dashboard is available through `pertisk-proxy` at https://monitor.13900hx.pertisk.com. The browser displays the initial administrator setup page.
- GreptimeDB stores logs from all six nodes, node metrics, container metrics mapped to pods, and Kubernetes events. Agents deliver telemetry over HTTP/3.
- Helm chart `pertisk-monitoring` 0.1.0 was published to https://charts.tools.thaidevops.co and downloaded to upgrade the lab release. The published chart defaults to the linux/amd64 lab image in `registry.tools.thaidevops.co`.

- The lab `nfs-client` StorageClass did not provision volumes for the monitoring claims. The server and GreptimeDB now use direct host directories pinned to `lab-ha-13900hx-wk-1` and `lab-ha-13900hx-wk-2`. Existing data was copied while both services were stopped. Replacing both pods preserved telemetry, logs from all six nodes, and a server metadata marker file.
- Helm release revision 12 runs image `lab-amd64-6`, including stored metric series and automatic rollups. All eight pods are ready without restarts. Existing telemetry and server metadata were retained, and all existing metrics received series identifiers. All six agents resumed delivery over HTTP/3. The server took about two minutes to start while GreptimeDB restarted and metrics were backfilled.
- The saved Helm release values now match the running deployment, with permission preparation disabled for GreptimeDB because it runs as root on this cluster.
- Helm chart `pertisk-monitoring` 0.1.1 was published to https://charts.tools.thaidevops.co with image `lab-amd64-6`. The downloaded chart matches the uploaded package. The browser displays the initial administrator setup page through the ingress after the upgrade.

- On 2026-12-28, all six lab nodes and all eight pods in the existing monitoring deployment were ready without restarts. All six agents delivered telemetry over HTTP/3. The server logged intermittent GreptimeDB timeouts and retried those requests. The main dashboard still required initial administrator setup.
- An isolated five-minute test on the lab cluster, through the `pertisk-proxy` ingress, stored 300,000 records at 1,000 records per second: 100,000 logs and 200,000 metrics. All 500 batches succeeded without retries. All 506 concurrent queries succeeded, with p95 latency of 234.7 ms. Agents on all six nodes collected logs and metrics without dropping records. After replacing the test server and database pods, all test records, the saved dashboard, and the administrator session remained. The browser signed in to this isolated dashboard, searched the retained logs, and displayed the saved dashboard. The isolated test deployment was then removed.

- Helm release revision 13 upgraded the lab to the published `pertisk-monitoring` 0.1.0 chart and image. All eight pods are ready, and the database disk monitor responds to authenticated requests from the server. Existing logs, metrics, events, server metadata, and Secrets were retained. All six nodes resumed sending logs and metrics.

## Published release

- The `0.1.0` tag published a [GitHub release](https://github.com/pertisktech/pertisk-monitoring/releases/tag/0.1.0), a multi-architecture linux/amd64 and linux/arm64 image, and Helm chart 0.1.0. Downloaded release files match their SHA-256 checksums, and the binary archives contain the expected architectures and dashboard.
- The earlier lab chart remains published as version 0.1.1.
- Helm chart 0.1.2 is the latest published chart and uses the multi-architecture linux/amd64 and linux/arm64 image 0.1.2. A dry run of `scripts/deploy-lab.py` preserved the existing lab storage nodes and ingress settings. The lab cluster still runs 0.1.0.

## Remaining release checks

1. Create the initial administrator on the lab dashboard and verify authenticated dashboard views through the ingress.
2. Align the image on `lab-ha-13900hx` with its installed chart: Helm chart 0.1.2 is installed, but its saved values still select image 0.1.0.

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
