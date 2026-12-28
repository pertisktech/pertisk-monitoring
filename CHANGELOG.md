# Changelog

## 0.1.0 — 2026-12-28

### Added

- Rust server and per-node agents for Kubernetes logs, events, hardware metrics, container metrics, optional GPU metrics, and application performance.
- HTTP/3 ingestion over QUIC with HTTPS fallback and a persistent agent disk spool.
- GreptimeDB telemetry storage, retention policies, PromQL queries, and one-minute metric rollups.
- React dashboard based on Spanline, with log context, saved searches, live logs, resource details, and deleted resource history.
- Custom dashboards with editable widgets, sharing, and JSON import and export.
- Alert rules, silences, and webhook, Slack, and email notifications.
- Local accounts, role-based access, cluster and namespace scopes, revocable ingestion tokens, and audit logs.
- Coordinated backups with verification and offline restore.
- Container images, a Helm chart, a local kind environment, and a release workflow.
- Generated OpenAPI specification and TypeScript API types.

### Deployment

- Monitor the bundled GreptimeDB volume in Kubernetes and stop ingestion when its free space is low.

- Support for `pertisk-proxy` ingress and configurable DNS, database probes, and Service IP families.
- Optional direct host path and NFS storage for the server and GreptimeDB.
- Container discovery for pertisk-kos cgroups and discovery of namespaces without UIDs.
- Script for publishing the Helm chart to https://charts.tools.thaidevops.co.

### Fixed

- Store metric series identifiers during ingestion and backfill existing metrics to speed up metric queries.
- Queue concurrent database reads and retry read queries that temporarily exceed the scan memory limit.
- Increase GreptimeDB temporary storage to prevent eviction during high ingestion.
- Automatically use rollups for metric queries over high-volume time ranges of at least 15 minutes.
- Allow browser requests over HTTP/2 and HTTP/3 by checking the origin against the request authority when the Host header is absent.

### Changed

- Add a shared deployment script for AMD64 and ARM64 lab clusters and use the multi-architecture release image as the Helm chart default.
- Publish tagged releases, with or without a `v` prefix, as multi-architecture Docker images to `registry.tools.thaidevops.co` and as Helm charts to https://charts.tools.thaidevops.co.
- Size bundled GreptimeDB buffers and caches according to the container memory limit.
- Add an isolated endurance test that records resource usage and verifies recovery after server and database crashes.
- Add retention and browser matrix tests and extend the load test to run for a specified duration.
