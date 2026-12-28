# Changelog

## 0.1.0 — Unreleased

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

- Support for `pertisk-proxy` ingress and configurable DNS, database probes, and Service IP families.
- Container discovery for pertisk-kos cgroups and discovery of namespaces without UIDs.
- Script for publishing the Helm chart to https://charts.tools.thaidevops.co.

### Fixed

- Allow browser requests over HTTP/2 and HTTP/3 by checking the origin against the request authority when the Host header is absent.
