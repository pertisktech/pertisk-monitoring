# Pertisk Monitoring

Pertisk Monitoring is a self-hosted platform for Kubernetes monitoring and logging. It brings cluster health, application logs, hardware metrics, and application performance into one chart dashboard.

## Summary

| Layer | Technology | Responsibility |
| --- | --- | --- |
| Collector | Rust | DaemonSet agent on each Linux node collects container logs, hardware metrics, and container metrics |
| API | Rust, Axum, Tokio, HTTP/3 over QUIC | Ingestion, queries, live streaming, authentication, and alerts |
| Database | [GreptimeDB](https://github.com/GreptimeTeam/greptimedb), redb | GreptimeDB stores logs, metrics, and events; redb stores application metadata |
| UI | Spanline template, React 19, TypeScript, Recharts | Dashboards, log explorer, hardware views, and performance views |
| Deployment | Docker, Helm | Single-node server and GreptimeDB StatefulSets, plus per-node agent DaemonSet |

## Documents

- [plan.md](plan.md): product scope, architecture, data model, API, security, and release criteria.
- [implementation.md](implementation.md): ordered implementation tasks with dependencies and acceptance criteria.
- [progress.md](progress.md): milestone tracking and open decisions.

## MVP outcome

A user installs the Helm chart into a Kubernetes cluster, signs in, and sees live and historical data for nodes, workloads, and pods. From a chart, the user can open the related logs and Kubernetes events for the same time range. Data survives server and agent restarts, and old data is removed automatically according to retention settings.

All work starts as planned. GreptimeDB is the selected telemetry database. Other technology choices and performance targets are proposed defaults to validate during implementation.
