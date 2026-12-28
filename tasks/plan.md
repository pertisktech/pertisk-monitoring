# Pertisk Monitoring Plan

## 1. Goals

Build one self-hosted system that lets operators:

- Monitor Kubernetes clusters, nodes, namespaces, workloads, pods, and containers.
- Search historical logs and follow live logs.
- Track hardware usage and health: CPU, memory, disk, network, and sensors.
- Track application performance: request rate, error rate, and latency.
- Build chart dashboards and receive alerts when something goes wrong.

The first release targets standard Kubernetes on Linux, using the standard HTTPS Kubernetes API. Optional compatibility with the QUIC-based `pertisk-k8s-rusts` project can be evaluated later.

## 2. Architecture

```mermaid
flowchart LR
    subgraph node["Each Kubernetes node"]
        logs["Container log files"]
        host["Host /proc and /sys"]
        apps["Application metrics endpoints"]
        agent["Rust agent (DaemonSet)"]
        spool["Local disk spool"]
        logs --> agent
        host --> agent
        apps --> agent
        agent --> spool
    end

    k8s["Kubernetes API"] --> watcher["Kubernetes watcher"]

    subgraph server["Rust server (StatefulSet)"]
        watcher --> ingest["Ingestion and validation"]
        ingest --> adapter["Storage adapter"]
        api["Axum API"] --> adapter
        alerts["Alert evaluator"] --> adapter
        api --> metadata["redb metadata"]
    end

    adapter <-->|"HTTP SQL API"| db["GreptimeDB (StatefulSet)"]
    spool -->|HTTP/3 batches, HTTPS fallback| ingest
    api -->|HTTP/3 REST and SSE| ui["React dashboard"]
    alerts --> notify["Webhook, email, Slack"]
```

The MVP runs the API, Kubernetes watcher, alert evaluator, and metadata store in one server process. GreptimeDB runs separately. The built React UI is served by the same process, so the browser uses a single origin.

### Repository layout

```text
pertisk-monitoring/
├── Cargo.toml                 # Rust workspace
├── crates/
│   ├── common/                # Shared data types, configuration, errors
│   ├── agent/                 # Node collector binary
│   ├── kube-watcher/          # Kubernetes resources and events
│   ├── storage/               # GreptimeDB adapter and redb metadata
│   ├── alerts/                # Alert rules and notifications
│   └── server/                # API server binary
├── web/                       # React + TypeScript application based on Spanline
├── deploy/
│   ├── helm/pertisk-monitoring/
│   └── local/                 # Local cluster and sample workloads
├── docs/                      # User and operations documentation
└── tasks/                     # Plan and task tracking
```

### Technology stack

| Area | Proposed choice |
| --- | --- |
| Async runtime and HTTP | Tokio, Axum, Tower, Quinn, h3, rustls |
| Kubernetes client | kube-rs, k8s-openapi |
| Serialization | Serde, serde_json |
| Telemetry storage | GreptimeDB standalone, HTTP SQL API |
| Query engine | GreptimeDB SQL and PromQL |
| Metadata storage | redb, an embedded Rust key-value database |
| Internal diagnostics | tracing, Prometheus-compatible metrics |
| Frontend | Spanline template, React 19, TypeScript, Vite, TanStack Router, TanStack Query |
| Styling | Spanline design tokens, Tailwind CSS 4, shadcn/ui, Radix UI, Lucide |
| Charts | Recharts, with matching custom SVG widgets for gauges and heatmaps |
| Tests | Cargo test, Vitest, Testing Library, Playwright, kind |

Pin compatible dependency versions in lockfiles during the foundation phase.

## 3. Data collection

### Kubernetes state

The server watches nodes, namespaces, pods, Deployments, ReplicaSets, StatefulSets, DaemonSets, Jobs, CronJobs, Services, and Events. Store current state and retain historical events. Track pod restarts, pending pods, OOMKilled containers, image pull failures, node conditions, and resource requests and limits.

### Logs

- Read CRI container logs from `/var/log/pods`, including stdout and stderr.
- Reassemble partial CRI lines and support optional multiline patterns.
- Parse JSON logs and extract severity, message, and trace ID when present.
- Handle log rotation, truncation, container restarts, and deleted pods.
- Save file checkpoints after the server acknowledges the corresponding data.
- Provide an optional Kubernetes API log fallback for clusters where host log files are unavailable.

### Hardware metrics

Collect every 15 seconds by default.

| Category | Metrics |
| --- | --- |
| CPU | Total and per-core usage, load average, frequency when available |
| Memory | Total, used, available, cache, swap |
| Disk | Filesystem usage, inodes, read/write throughput, IOPS, latency |
| Network | Receive/transmit throughput, packets, errors, drops |
| Sensors | Temperature, fan speed, and power from Linux hwmon when available |
| GPU | Optional utilization, memory, temperature, and power through DCGM exporter metrics |
| Containers | CPU, CPU throttling, memory, disk I/O, and OOM events from cgroup v2 |

Mark unavailable sensors as unsupported in the UI. Read container network metrics from the pod network namespace when permissions allow, and document any gaps.

### Application performance

Scrape Prometheus-format endpoints discovered through pod annotations. Support counters, gauges, and histograms. Calculate request rate, error rate, and p50, p95, and p99 latency from histogram buckets. Include Kubernetes resource requests and limits to show utilization against allocated capacity.

## 4. Database: GreptimeDB

Use the open-source, Apache-2.0 edition of [GreptimeDB](https://github.com/GreptimeTeam/greptimedb), a Rust observability database, to store logs, metrics, and Kubernetes events. Run it as a separate standalone service with persistent storage.

The Rust server accesses GreptimeDB through a storage adapter. The initial implementation uses GreptimeDB's HTTP SQL API for writes and queries. Add the [GreptimeDB Rust ingester](https://github.com/GreptimeTeam/greptimedb-ingester-rust) over gRPC and PromQL support as a later optimization. Pin GreptimeDB to version 1.3.3.

Keep users, roles, dashboards, alert rules, and application settings in redb, an embedded Rust key-value database on the server's persistent volume.

### Write path

1. The Rust API authenticates the agent and validates and normalizes the incoming batch.
2. The storage adapter maps logs, metrics, and events to their GreptimeDB tables.
3. The adapter writes the records to GreptimeDB.
4. After GreptimeDB confirms all writes, the API acknowledges the agent and publishes new logs to live subscribers.
5. If GreptimeDB is unavailable, return a retryable error. Agents retain unacknowledged batches in their disk spool.

Configure and test GreptimeDB's write-ahead log durability before release. Document whether the chosen settings protect against process crashes, node failures, or both.

Delivery is at least once. A batch can span multiple tables, so a failure may leave a partial write. Give each record a stable ID derived from its source and position, and preserve that ID and timestamp when retrying. Use GreptimeDB primary keys and time indexes to deduplicate repeated writes. Include the record ID in log and event keys so distinct records with the same timestamp remain separate. Validate this behavior, including its effect on cardinality, with integration tests.

### Read path

- Use SQL for logs, events, and resource-filtered telemetry.
- Use PromQL or SQL for metric time series, counter rates, and histogram percentiles.
- Filter by time range first, then by cluster, namespace, node, pod, and other labels.
- Create inverted indexes for frequently filtered resource fields and a full-text index for log messages.
- Build queries on the server from validated filters and parameterized values.
- Apply authorization filters inside every query before returning data, counts, or metric names.
- Limit query time, concurrency, time range, and returned points.
- Implement live log streaming in the Rust API, with historical queries served by GreptimeDB.

### Data model

Common resource fields:

```text
cluster_id, node, namespace, workload_kind, workload_name,
pod, pod_uid, container, labels
```

| Record | Storage | Fields |
| --- | --- | --- |
| Log | GreptimeDB `logs` table | timestamp, record_id, observed_timestamp, resource, severity, stream, message, attributes, trace_id |
| Metric | GreptimeDB metric tables | timestamp, resource, metric_name, metric_type, value, labels, histogram data |
| Event | GreptimeDB `kubernetes_events` table | timestamp, record_id, resource, event_uid, type, reason, message, count |
| Metadata | redb | users, roles, clusters, agent credentials, current Kubernetes resources, dashboards, saved searches, alert rules, retention settings |

Map frequently filtered resource fields to tags, timestamps to time indexes, and remaining values to fields. Store less frequently queried attributes as structured data. Choose the final metric table layout during T08 based on compatibility with PromQL and expected cardinality.

Store timestamps in UTC. Use pod UIDs to distinguish pods that reuse the same name. Retain resource metadata with telemetry so logs remain searchable after a pod is deleted.

### Retention and maintenance

Configure GreptimeDB table TTL policies with these proposed defaults:

- Raw metrics: 15 days.
- Logs: 7 days.
- Kubernetes events: 14 days.
- One-minute metric rollups: 90 days, added after the initial vertical slice.

GreptimeDB manages compression and compaction. Monitor disk usage and stop accepting new writes when disk space is low, before the volume is full. Reject or handle telemetry older than the configured retention period explicitly.

### Deployment limits

The MVP uses GreptimeDB standalone in a single-replica StatefulSet with a persistent volume. The Rust server runs in a separate single-replica StatefulSet with its own volume for redb. Keep GreptimeDB accessible only within the cluster through an internal Service.

Back up both GreptimeDB and redb before production release. Evaluate GreptimeDB distributed mode and object storage later if the deployment needs to scale.

## 5. API

### Transport

Use HTTP/3 over QUIC as the preferred transport for agent ingestion, heartbeats, and browser access to the Rust API.

- Implement HTTP/3 with Quinn, h3, and rustls. Route HTTP/3, HTTP/2, and HTTP/1.1 requests through the same Axum application so authentication, validation, and authorization are consistent.
- Expose HTTP/3 on UDP and HTTPS on TCP, normally on the same port number. Advertise HTTP/3 to browsers with the `Alt-Svc` header.
- Agents try HTTP/3 first and fall back to HTTPS over HTTP/2 or HTTP/1.1 when QUIC is unavailable. Reuse the same batch ID on retries and periodically retry HTTP/3.
- Verify TLS certificates and hostnames on every transport. Support a custom CA for private clusters. A certificate verification failure must stop the request.
- Support streaming Server-Sent Events over HTTP/3 and the fallback transports.
- Expose both UDP and TCP ports in Kubernetes Services, Ingress or Gateway configuration, and NetworkPolicies.
- Keep internal GreptimeDB connections on its SQL API, and keep standard Kubernetes API access over HTTPS.
- Allow plain HTTP only on loopback for local development.

### Endpoints

Version all public endpoints under `/api/v1` and publish an OpenAPI specification. Generate TypeScript client types from that specification.

| Method and path | Purpose |
| --- | --- |
| `POST /api/v1/ingest` | Submit a compressed telemetry batch |
| `POST /api/v1/agents/heartbeat` | Report agent health and version |
| `GET /api/v1/clusters` | List accessible clusters |
| `GET /api/v1/resources/{kind}` | List Kubernetes resources |
| `GET /api/v1/resources/{kind}/{id}` | Get resource details |
| `POST /api/v1/metrics/query` | Query metric time series with filters and aggregation |
| `GET /api/v1/metrics/names` | List available metric names |
| `POST /api/v1/logs/search` | Search logs with filters and cursor pagination |
| `GET /api/v1/logs/stream` | Stream live logs using Server-Sent Events |
| `GET /api/v1/events` | Query Kubernetes events |
| `GET, POST, PUT, DELETE /api/v1/dashboards` | Manage dashboards and widgets |
| `GET, POST, PUT, DELETE /api/v1/alerts` | Manage alert rules |
| `GET /api/v1/alerts/active` | List firing alerts |
| `POST /api/v1/auth/login` | Sign in |
| `POST /api/v1/auth/logout` | Sign out |
| `GET /api/v1/auth/me` | Get current user and permissions |
| `GET /health/live`, `GET /health/ready` | Health checks |

Use consistent error responses containing a code, message, and request ID. Return `429` or `503` with `Retry-After` under overload. Live streams send heartbeats and notify clients when events are dropped because the client is too slow.

## 6. React dashboard

### Spanline template

Build the admin dashboard from the Spanline template at `/Users/dotnetnat/projects/pertisk-tech/designs/spanline` (`../designs/spanline` relative to this repository). Copy the template source into `web/` so this repository contains everything needed to build the application. Check the template's usage and redistribution terms before copying or distributing it.

Preserve Spanline's visual design and reuse its components:

- Collapsible sidebar, top bar, responsive mobile navigation, and Ctrl/Cmd+K search palette from `src/components/ops/shared.tsx`.
- Default dark theme and optional light theme from `src/components/ops/theme.tsx`.
- Dark neutral surfaces, violet accents, cyan and pink chart colors, and design tokens from `src/styles.css`.
- Geist for interface text and Geist Mono for metrics, identifiers, and logs. Bundle these fonts locally for offline Kubernetes installations.
- Shared page headings, KPI cards, filterable tables, dialogs, and detail drawers.

Rename the product to Pertisk Monitoring in `src/config/site.ts` and update the logo, favicons, and page metadata. Replace demo data and demo authentication with calls to the Rust API. Keep synthetic data only in an explicit development mode.

| Monitoring page | Spanline source to adapt |
| --- | --- |
| Overview | `src/components/ops/overview.tsx`: KPI cards, charts, health summaries |
| Nodes, hardware, and performance | `src/components/ops/analytics-pages.tsx`: usage and health views |
| Workloads, pods, logs, and events | `src/components/ops/requests-page.tsx`: filters, tables, CSV export, detail drawers |
| Alerts | `src/components/ops/admin-pages.tsx`: alert and rule views |
| Settings and team | `src/components/ops/admin-pages.tsx` and `src/components/ops/workspace-pages.tsx` |
| Sign-in and initial setup | `src/components/public/auth-pages.tsx` |
| Custom dashboards | Spanline shared layout, cards, dialogs, and chart styles |

Remove AI-specific pages and features such as model routing, token usage, provider billing, and the demo AI assistant. The initial release opens directly to sign-in or the dashboard; the marketing landing page and public signup are outside the MVP.

Retain TanStack Router in a client-side Vite build and serve the frontend as static files from the Rust API server. During T02, validate a static SPA build that supports dynamic resource routes and direct page reloads. Proxy API requests to the Rust server during frontend development.

### Pages


| Page | Content |
| --- | --- |
| Overview | Cluster health, node and pod counts, CPU, memory, disk, network, error logs, active alerts |
| Nodes | Node list and hardware detail charts |
| Workloads and pods | Status, restarts, resource usage, requests, limits, events, and logs |
| Log explorer | Search, severity filters, log volume histogram, live tail, surrounding context, export |
| Hardware | CPU cores, memory, disks, network interfaces, temperatures, fans, and GPUs |
| Performance | Request rate, error rate, latency percentiles, slow endpoints, resource saturation |
| Events | Filterable Kubernetes event timeline |
| Dashboards | Create, edit, resize, and share dashboard widgets |
| Alerts | Rules, active alerts, history, silences, notification channels |
| Settings | Users, clusters, agent tokens, retention, storage usage |

Global controls select the cluster, namespace, time range, and refresh interval. Store filters in the URL so views can be shared. Selecting a time range on a chart opens matching logs and events.

Widgets include line charts, area charts, bar charts, histograms, gauges, stat cards, heatmaps, and tables. Use Spanline's chart colors and styles across all widgets. Support light and dark themes, responsive layouts, keyboard navigation, and loading, empty, and error states.

## 7. Security

- Bootstrap the first administrator through a one-time setup flow using a generated secret.
- Hash passwords with Argon2id. Use secure, HttpOnly, SameSite session cookies and CSRF protection.
- Provide Admin, Editor, and Viewer roles, with optional cluster and namespace restrictions.
- Give each cluster a separate revocable ingestion credential. Bind ingested cluster identity to that credential.
- Use TLS for agent and browser traffic outside local development, including TLS 1.3 for HTTP/3.
- Enable GreptimeDB authentication and store its credentials in Kubernetes Secrets. Restrict network access to the Rust server and authorized backup jobs.
- Grant the Kubernetes watcher read-only access to required resources, excluding Secrets.
- Mount host paths read-only wherever possible. Limit elevated permissions to the agent features that need them.
- Redact configured sensitive log fields before sending data, and render log content as plain text.
- Record audit events for sign-ins, permission changes, dashboard changes, and configuration changes.

## 8. Delivery phases

| Phase | Result | Exit condition |
| --- | --- | --- |
| 1. Foundation | Workspace, frontend, CI, shared contracts | Rust and web builds pass in CI |
| 2. Storage | GreptimeDB integration and metadata storage | Data survives crashes and can be queried |
| 3. Collection | Kubernetes, log, hardware, and performance collectors | A local cluster sends all telemetry types |
| 4. API and security | Authenticated ingestion and query APIs | API tests cover access control and queries |
| 5. Dashboard | React monitoring UI | User can investigate a failing pod from chart to logs |
| 6. Alerts and customization | Alerts, notifications, custom dashboards | Alert fires, notifies, and resolves |
| 7. Release | Helm deployment, tests, backups, documentation | Release checklist passes |

Build a thin end-to-end slice early: collect one CPU metric and one log stream, store both, and display them in React. Then expand each collector and page. Add authentication before exposing the service beyond local development.

### Completion sequence

The planned features are implemented and have been deployed to a dedicated local kind cluster:

1. Storage integration, database-side aggregation, PromQL queries, and storage integration tests (T04, T07–T10): complete.
2. Log rotation, Kubernetes API log collection, hardware and GPU metrics, and streaming Kubernetes watches (T11–T15): complete.
3. API contract, dashboard, notifications, and custom dashboards (T16–T27): complete.
4. Container images, Helm deployment, a local kind environment, backups, self-monitoring, and rollups (T05, T28–T30): complete.
5. End-to-end verification and release documentation (T31–T32): initial verification and documentation are complete. The platform runs on the `lab-ha-13900hx` cluster at https://monitor.13900hx.pertisk.com, and Helm chart 0.1.2 is published to https://charts.tools.thaidevops.co. A three-minute load test and the Chromium, Firefox, and WebKit browser matrices passed. Lab data persists across server and database pod replacements. A three-minute load test reached 29,683.8 records per second, approximately 99% of the proposed maximum ingestion rate. Automatic rollups now speed up one-hour dashboard queries over large volumes of metrics. Kubernetes deployments monitor both server and database disk space, and bounded filesystem tests verified rejection and recovery when either volume fills. A 15-minute local endurance test at 2,000 records per second and an isolated five-minute lab test passed, including crash recovery. A further 15-minute endurance test sustained 30,068.7 records per second with crash recovery, and disk exhaustion tests passed on disk-backed ext4 filesystems. The multi-architecture 0.1.0 release is published and running on the lab cluster.

Track the verified status of each task in [implementation.md](implementation.md) and [progress.md](progress.md).

## 9. Proposed performance targets

Validate these targets on a documented reference machine, for example 4 CPU cores and 8 GB RAM for the server.

- Sustain 10,000 log records per second and 20,000 metric samples per second.
- Return typical one-hour dashboard queries within 2 seconds at p95.
- Show newly collected data in the UI within 5 seconds under normal load.
- Keep each agent near or below 100 MB memory and 100 millicores CPU under normal load.
- Preserve every acknowledged batch across a process crash.
- Bound memory usage during ingestion spikes and slow live-stream clients.

## 10. Later releases

- Multiple clusters with a central server; include `cluster_id` in the data model from the start.
- OIDC single sign-on.
- OpenTelemetry ingestion for logs, metrics, and traces.
- Distributed tracing views.
- Standalone agents for Linux servers outside Kubernetes.
- Anomaly detection and capacity forecasting.
- GreptimeDB distributed deployment, object storage, and high availability.
- Compatibility with `pertisk-k8s-rusts` QUIC transport.

## 11. Risks

| Risk | Response |
| --- | --- |
| GreptimeDB upgrades or partial writes affect stored data | Pin versions, isolate access behind a storage adapter, and run retry, crash, upgrade, and restore tests |
| High log volume fills disks | Compression, retention, disk limits, and backpressure |
| Too many metric label combinations | Cardinality limits and warnings |
| Agent needs broad host access | Minimal read-only mounts and separate optional permissions |
| Large dashboards overload the server | Downsampling, query limits, and caching |
| Adapting Spanline changes its visual consistency or static deployment | Reuse shared components, verify the static build early, and compare pages across themes and screen sizes |
| Networks block UDP traffic | Fall back to HTTPS over TCP and periodically retry HTTP/3 |
| Differences between Kubernetes distributions | Test standard Kubernetes first and document supported versions |

## 12. Related local projects

Review these neighboring projects for reusable ideas during implementation:

- `../pertisk-logs`: Rust log streaming.
- `../pertisk-hw`: React and Rust hardware monitoring.
- `../pertisk-k8s-rusts`: Kubernetes components and log collection.
- `../pertisk-chart`: Helm chart distribution.
