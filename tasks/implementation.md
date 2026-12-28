# Implementation Tasks

See [plan.md](plan.md) for the product and architecture. Mark a task complete when its acceptance criteria pass.

## Phase 1: Foundation

- [x] **T01 — Create the Rust workspace.** Depends on: none.
  - Create the crates described in the plan and add shared dependency versions.
  - Add formatting, Clippy, and test commands to a Makefile.
  - Acceptance: `cargo build --workspace` and `cargo test --workspace` succeed.

- [x] **T02 — Import and adapt the Spanline React template.** Depends on: none.
  - Check usage and redistribution terms, then copy `/Users/dotnetnat/projects/pertisk-tech/designs/spanline` into `web/`, excluding installed dependencies and build output.
  - Retain React 19, TypeScript, Vite, TanStack Router, Tailwind CSS 4, Recharts, and Spanline's shared components and styles.
  - Rebrand the application as Pertisk Monitoring and bundle Geist fonts locally.
  - Replace the sidebar navigation with monitoring pages and remove AI-specific pages, billing, and the marketing landing page.
  - Isolate demo data and demo accounts to an explicit development mode.
  - Add TanStack Query and verify a static build that the Rust server can serve, including dynamic routes.
  - Retain linting, type checking, and unit test commands, and update template tests.
  - Acceptance: the application builds, and the Spanline-based shell displays monitoring navigation in light and dark themes.

- [x] **T03 — Define shared data contracts.** Depends on: T01.
  - Define versioned log, metric, event, resource, and batch types.
  - Include cluster IDs and pod UIDs in resource identity.
  - Acceptance: serialization tests cover every record type and reject unsupported schema versions.

- [x] **T04 — Add configuration and CI.** Depends on: T01, T02.
  - Load server and agent configuration from files and environment variables.
  - Add CI for Rust formatting, Clippy, tests, frontend checks, and dependency audits.
  - Run storage integration tests against the pinned GreptimeDB version.
  - Acceptance: invalid configuration fails at startup with a clear error, and CI runs on every change.
  - Result: Configuration and CI are implemented. CI includes GreptimeDB integration tests, API contract checks, and dependency audits.

- [x] **T05 — Set up a local development environment.** Depends on: T01, T02.
  - Create a kind cluster setup with sample workloads that emit logs, errors, and HTTP metrics.
  - Run GreptimeDB standalone locally with persistent storage.
  - Add a development mode that generates synthetic telemetry.
  - Acceptance: documented commands start the local environment and sample workloads.
  - Result: The dedicated kind cluster starts with sample workloads through `scripts/kind.sh up`.

## Phase 2: GreptimeDB and metadata storage

- [x] **T06 — Implement the storage interface and metadata store.** Depends on: T03.
  - Define storage traits for writing and querying telemetry.
  - Store users, current Kubernetes resources, dashboards, and settings in redb.
  - Add versioned schema migrations.
  - Acceptance: metadata persists after restart and migrations are tested.

- [x] **T07 — Connect the Rust server to GreptimeDB.** Depends on: T05, T06.
  - Pin a stable open-source GreptimeDB version and verify compatibility with the Rust ingester and PostgreSQL client.
  - Add connection pooling, authentication, health checks, timeouts, and retry handling.
  - Run a prototype that writes and reads a log, a metric, and a Kubernetes event.
  - Acceptance: the server connects to local GreptimeDB, completes the prototype round trip, and reports database outages clearly.
  - Result: Uses GreptimeDB v1.3.3 through its HTTP SQL API with pooled HTTP connections, authentication, timeouts, and retries. The optional gRPC ingester and PostgreSQL client are deferred.

- [x] **T08 — Create GreptimeDB tables and write telemetry.** Depends on: T07.
  - Create versioned tables for logs, metrics, and Kubernetes events, with time indexes, tags, and fields.
  - Choose a metric layout that supports counters, gauges, histograms, and PromQL.
  - Implement batched writes and acknowledge agents only after GreptimeDB confirms every write.
  - Configure and verify write-ahead log durability.
  - Acceptance: all telemetry types persist after restart, and partial write failures return a retryable error.
  - Result: Telemetry tables, PromQL-compatible metrics, and rollup tables are implemented. Helm enables synchronous WAL writes.

- [x] **T09 — Implement metric and log queries.** Depends on: T08.
  - Use SQL and PromQL for time-range filters, label filters, and aggregations.
  - Support counter rates, counter resets, histogram percentiles, and downsampling.
  - Add full-text log search, resource indexes, and cursor pagination.
  - Build queries from validated filters and parameterized values.
  - Acceptance: query tests cover each aggregation, late records, empty results, pagination, and authorization filters.
  - Result: Database-side aggregation, PromQL, full-text and resource indexes, and cursor pagination are implemented.

- [x] **T10 — Add deduplication, retention, and storage monitoring.** Depends on: T08.
  - Assign stable record IDs and configure primary keys to deduplicate retries.
  - Configure GreptimeDB TTL policies separately for logs, metrics, and events.
  - Monitor disk usage, reject writes when space is low, and report storage usage.
  - Acceptance: retried batches appear once, distinct records with identical timestamps are preserved, and expired data is removed.
  - Result: Deduplication, retention, and storage reporting are implemented. The server can monitor a mounted database directory; Kubernetes reports database storage through GreptimeDB.

## Phase 3: Collection

- [x] **T11 — Implement agent transport and buffering.** Depends on: T03.
  - Send compressed batches over HTTP/3 with authentication, using HTTPS over HTTP/2 or HTTP/1.1 as fallback.
  - Verify TLS certificates, reuse batch IDs across retries, and periodically retry HTTP/3.
  - Add a bounded disk spool, retries with exponential backoff, and heartbeats.
  - Record and expose dropped-data counts when the spool reaches its limit.
  - Acceptance: the agent resumes delivery after a server outage and stays within configured disk limits.
  - Result: Verified HTTP/3, HTTPS fallback, and recovery after a server restart in the local kind cluster.

- [x] **T12 — Collect container logs.** Depends on: T11.
  - Parse CRI logs, stdout, stderr, partial lines, and JSON messages.
  - Handle rotation and truncation, and persist checkpoints after acknowledgment.
  - Add configurable redaction and a Kubernetes API fallback.
  - Acceptance: tests cover rotation, multiline logs, restarts, and malformed input.
  - Result: Verified collection of sample container logs in the local kind cluster.

- [x] **T13 — Collect hardware and container metrics.** Depends on: T11.
  - Read Linux `/proc`, `/sys`, hwmon, and cgroup v2.
  - Collect CPU, memory, disk, network, temperature, and container metrics.
  - Add optional GPU metrics from DCGM exporter.
  - Acceptance: fixture tests verify metric calculations, and missing sensors are reported as unavailable.
  - Result: Verified hardware and container metrics in the local kind cluster, including containers under `kubelet.slice`. GPU collection is covered by fixture tests.

- [x] **T14 — Watch Kubernetes resources and events.** Depends on: T03, T06.
  - Watch cluster resources and events with kube-rs.
  - Recover from disconnected watches and retain metadata for deleted pods.
  - Share resource metadata with agents or let agents discover pods on their own node.
  - Acceptance: creating, restarting, and deleting a pod updates the stored state and events.
  - Result: Verified resource discovery, container restarts, pod deletion, and retained deleted-pod history in the local kind cluster.

- [x] **T15 — Scrape application performance metrics.** Depends on: T11, T14.
  - Discover annotated endpoints and parse Prometheus metrics.
  - Add scrape timeouts, response size limits, and cardinality limits.
  - Restrict scraping to discovered cluster workloads.
  - Acceptance: sample HTTP workloads produce request rate, error rate, and latency data.
  - Result: Verified request rate, error rate, and latency data from the sample HTTP application.

## Phase 4: API and security

- [x] **T16 — Build the API server and ingestion endpoint.** Depends on: T08, T11.
  - Create the Axum server with health checks, request IDs, structured logging, and graceful shutdown.
  - Serve HTTP/3 over QUIC and HTTPS over TCP through the same router, and advertise HTTP/3 with `Alt-Svc`.
  - Validate batches and limit compressed and decompressed request sizes.
  - Apply backpressure when storage is overloaded.
  - Acceptance: valid batches are stored over HTTP/3 and fallback transports, invalid batches return clear errors, and overload returns retryable responses.

- [x] **T17 — Implement authentication and authorization.** Depends on: T06, T16.
  - Add initial administrator setup, password hashing, sessions, and CSRF protection.
  - Add Admin, Editor, and Viewer roles with cluster and namespace scopes.
  - Add revocable ingestion credentials and audit logging.
  - Acceptance: tests verify that unauthorized users cannot read, write, or stream restricted data.

- [x] **T18 — Build query and live-stream APIs.** Depends on: T09, T14, T17.
  - Implement resource, metric, log, and event endpoints.
  - Add Server-Sent Events for live logs with heartbeats and slow-client handling.
  - Enforce query limits and authorization on every endpoint.
  - Acceptance: integration tests cover filtering, pagination, streaming, and permission boundaries.

- [x] **T19 — Publish the API contract.** Depends on: T18.
  - Generate an OpenAPI specification and TypeScript client types.
  - Check for contract drift in CI.
  - Acceptance: the frontend uses generated types and CI fails when generated output is stale.
  - Result: The frontend derives shared data types from the generated API contract.

## Phase 5: React dashboard

- [x] **T20 — Build the application shell and sign-in.** Depends on: T02, T17.
  - Connect Spanline's sign-in and initial setup screens to the Rust authentication API.
  - Adapt Spanline's sidebar, top bar, search palette, and theme toggle.
  - Add global cluster, namespace, and time filters.
  - Store shareable filters in the URL.
  - Acceptance: users can sign in and out, and a shared URL restores the same filters.

- [x] **T21 — Build overview, node, and hardware pages.** Depends on: T13, T19, T20.
  - Adapt Spanline's overview KPI cards and health views, using Recharts with Spanline chart colors.
  - Show cluster health and node status.
  - Chart CPU, memory, disk, network, sensors, and optional GPUs.
  - Acceptance: charts display stored and live data, including empty and unsupported sensor states.

- [x] **T22 — Build workload, pod, and event pages.** Depends on: T19, T20.
  - Reuse Spanline's filterable tables and detail drawers.
  - Show resource lists, pod details, restarts, requests, limits, and events.
  - Link each resource to its logs and metrics.
  - Acceptance: a user can move from a failing workload to the affected pod and its events.

- [x] **T23 — Build the log explorer.** Depends on: T12, T19, T20.
  - Adapt Spanline's request explorer filters, table, export controls, and detail drawer.
  - Add search, filters, log volume charts, virtualized results, and live tail.
  - Add surrounding log context, pause and resume, and export.
  - Acceptance: users can find historical logs and follow new logs, and the live view reconnects after interruption.

- [x] **T24 — Build performance views and correlation.** Depends on: T15, T21, T22, T23.
  - Adapt Spanline's analytics charts and retain its theme tokens.
  - Chart request rate, errors, latency percentiles, and resource saturation.
  - Allow selection of a chart time range to open related logs and events.
  - Acceptance: a user can investigate an injected application error using metrics, logs, and events together.

## Phase 6: Alerts and custom dashboards

- [x] **T25 — Implement alert evaluation.** Depends on: T18.
  - Support metric thresholds, log count thresholds, and missing-agent alerts.
  - Add pending, firing, and resolved states, duration requirements, and silences.
  - Persist alert state across restarts.
  - Acceptance: tests cover firing, recovery, silencing, and restart behavior.

- [x] **T26 — Add notifications and alert UI.** Depends on: T20, T25.
  - Send webhook, email, and Slack notifications with retries.
  - Store notification secrets securely and add test-notification actions.
  - Build pages for rules, active alerts, history, and silences using Spanline's alert and admin components.
  - Acceptance: a triggered alert sends a notification and a later resolution notification.

- [x] **T27 — Build custom dashboards and saved searches.** Depends on: T24.
  - Allow users to create, edit, duplicate, and delete dashboards.
  - Support widget resizing, shared dashboards, JSON import and export, and saved log searches.
  - Use Spanline cards, dialogs, and chart styles for custom dashboard widgets.
  - Acceptance: dashboard changes persist and respect user permissions.

## Phase 7: Deployment and release

- [x] **T28 — Build container images and the Helm chart.** Depends on: T16.
  - Build multi-architecture images for amd64 and arm64.
  - Deploy the server as a single-replica StatefulSet with persistent storage for redb.
  - Deploy GreptimeDB standalone as a separate single-replica StatefulSet with persistent storage, or allow configuration of an existing GreptimeDB instance.
  - Expose GreptimeDB through an internal Service and wait for it during server startup.
  - Deploy agents as a DaemonSet with configurable tolerations.
  - Add RBAC, Secrets, probes, resource limits, and NetworkPolicies.
  - Expose UDP and TCP ports for HTTP/3 and HTTPS fallback, and configure TLS certificates.
  - Acceptance: a fresh kind cluster installs, upgrades, and uninstalls successfully, with an option to retain data.
  - Result: Installed and upgraded successfully in the local kind cluster and on the six-node lab cluster `lab-ha-13900hx`. Helm lint passes. `scripts/test-retention.py` verified uninstall with retained data, reinstallation, and uninstall with data removal in an isolated local namespace. Current images were built for linux/amd64 and linux/arm64. Chart 0.1.0 is published to https://charts.tools.thaidevops.co. The chart supports optional host path and NFS volumes for the server and GreptimeDB; lab data survived replacement of both pods using host paths.

- [x] **T29 — Add backup and restore.** Depends on: T10, T28.
  - Back up GreptimeDB telemetry and redb metadata using supported backup procedures.
  - Pause ingestion during coordinated backups to keep the two stores consistent.
  - Document restore and upgrade procedures.
  - Acceptance: a restored backup returns the same telemetry, users, and dashboards.
  - Result: Backup creation and verification succeeded in the local kind cluster. Restore is covered by an integration test using separate databases.

- [x] **T30 — Add self-monitoring and metric rollups.** Depends on: T10, T16.
  - Expose ingestion rates, query latency, storage size, agent health, and dropped records.
  - Collect GreptimeDB health and storage metrics.
  - Add one-minute metric rollups for longer time ranges using a scheduled Rust job, and evaluate GreptimeDB Flow for this purpose.
  - Acceptance: an internal dashboard shows system health, and rollup queries match expected aggregates.
  - Result: System health and rollups are available in the dashboard and API. Automatic queries also use rollups for high-volume ranges of at least 15 minutes.

- [x] **T31 — Run end-to-end, load, and security tests.** Depends on: T24, T26, T27, T28, T29, T30.
  - Test the main user flows on desktop and mobile browsers in both light and dark themes.
  - Verify visual consistency with Spanline and confirm that production pages use API data and contain no demo accounts.
  - Run load, crash recovery, disk-full, and network interruption tests.
  - Test HTTP/3 ingestion and live streaming, fallback when UDP is blocked, and rejection of untrusted certificates.
  - Review permissions and run dependency vulnerability scans.
  - Acceptance: the release meets the targets in the plan or documents revised targets, and critical issues are resolved.
  - Result: Automated tests, a short load test, browser checks, and dependency scans were run. The lab cluster verified log, metric, and event collection and HTTP/3 delivery. A three-minute load test stored 360,000 records at 2,000 records per second without errors after GreptimeDB memory limits were configured. Chromium, Firefox, and WebKit passed all ten dashboard pages on desktop and mobile in both themes. A three-minute test with increased local resources stored 5,352,000 records at 29,683.8 records per second, approximately 99% of the proposed 30,000 records per second target, without failures. Disk exhaustion and recovery passed using bounded filesystems for both the server and GreptimeDB. A 15-minute local endurance test stored 1,804,495 records at approximately 2,000 records per second and retained all acknowledged data across server and database crashes. An isolated five-minute lab test stored 300,000 records and retained them after replacing the server and database pods. A subsequent 15-minute endurance test stored 27,075,022 records at 30,068.7 records per second without ingestion retries and preserved acknowledged data across crashes. Disk exhaustion and recovery also passed on bounded, disk-backed ext4 filesystems.

- [ ] **T32 — Write documentation and prepare the first release.** Depends on: T31.
  - Document local development, installation, configuration, architecture, backup, and troubleshooting.
  - Add a changelog and versioned release artifacts.
  - Acceptance: a new user can install the release and view monitoring data by following the documentation.
  - Progress: Documentation, changelog, and release workflow are prepared. The multi-architecture 0.1.0 release is published to GitHub, the container registry, and https://charts.tools.thaidevops.co. Its release artifacts passed checksum verification. The lab cluster runs 0.1.0 with database disk monitoring. The main lab dashboard still requires initial administrator setup.

## Early integration checkpoint

After T08, T11, and T16, connect a minimal path for one CPU metric and one log stream. Add temporary local query endpoints and display both data types in React before completing all collectors and pages. Keep this early version on localhost until authentication is complete.

## Definition of done

- The feature works end to end and includes relevant automated tests.
- API and UI enforce the user's permissions.
- Loading, empty, and error states are handled in the UI.
- UI pages follow the Spanline design in light and dark themes.
- Documentation is updated for new configuration or user-facing behavior.
- [progress.md](progress.md) reflects the current status.
