# Pertisk Monitoring

Kubernetes monitoring and logging with a Rust API, Rust collection agents, GreptimeDB, and a React dashboard based on Spanline.

## Local development

Requirements: Rust stable, Node.js 22 or newer, Docker, and OpenSSL.

```sh
make db
cargo build --workspace
cd web && npm ci && npm run build && cd ..
make dev
```

Open <https://localhost:8443>. The development server generates a self-signed certificate in `.data/tls/cert.pem`; trust that certificate in your browser for local development.

Read the initial setup token:

```sh
cat .data/server/setup-token
```

Create an administrator with a password of at least 12 characters. The development agent generates synthetic telemetry. To collect real host metrics instead:

```sh
PERTISK_DEMO=false make dev
```

If a separate GreptimeDB container already uses port 14000, stop it or change the port before running `make db`.

For frontend development, run `npm run dev` in `web/`. The development proxy expects a local server on `http://127.0.0.1:8080`.

## Configuration

The server and agent accept `--config path/to/config.json`. Environment variables override values in that file. For example, `{"LISTEN":"127.0.0.1:8080"}` corresponds to `PERTISK_LISTEN`.

### Server

| Variable | Default | Description |
| --- | --- | --- |
| `PERTISK_LISTEN` | `127.0.0.1:8080` | TCP and UDP listening address |
| `PERTISK_QUIC_LISTEN` | Same as `PERTISK_LISTEN` | Optional separate UDP address |
| `PERTISK_TLS_CERT`, `PERTISK_TLS_KEY` | None | TLS certificate and private key; enables HTTP/3 and HTTPS |
| `PERTISK_GREPTIME_URL` | `http://127.0.0.1:4000` | GreptimeDB HTTP API |
| `PERTISK_GREPTIME_USER`, `PERTISK_GREPTIME_PASSWORD` | None | GreptimeDB credentials |
| `PERTISK_DATA_DIR` | `.data/server` | Metadata database |
| `PERTISK_WEB_DIR` | `web/dist` | Built frontend |
| `PERTISK_CLUSTER_ID` | `default` | Cluster identifier |
| `PERTISK_INGEST_TOKEN` | None | Initial ingestion token, at least 16 characters |
| `PERTISK_KUBERNETES` | `false` | Collect Kubernetes resources and events using the current kubeconfig or service account |
| `PERTISK_ALERT_WEBHOOK` | None | Webhook receiving firing and resolved alerts |

Additional ingestion tokens can be created on the Settings page.

### Agent

| Variable | Default | Description |
| --- | --- | --- |
| `PERTISK_SERVER_URL` | `https://127.0.0.1:8443` | Server URL |
| `PERTISK_INGEST_TOKEN` | Required | Ingestion token |
| `PERTISK_CA_CERT` | None | Custom CA certificate |
| `PERTISK_TRANSPORT` | `auto` | `auto`, `h3`, or `tcp`; automatic mode prefers HTTP/3 and falls back to HTTP/2 or HTTP/1.1 |
| `PERTISK_CLUSTER_ID` | `default` | Cluster identifier |
| `PERTISK_NODE_NAME` | Hostname | Node name |
| `PERTISK_DATA_DIR` | `.data/agent` | Persistent spool and log checkpoints |
| `PERTISK_LOG_PATH` | `/var/log/pods` | Container log directory |
| `PERTISK_PROC_PATH`, `PERTISK_SYS_PATH`, `PERTISK_CGROUP_PATH` | `/proc`, `/sys`, `/sys/fs/cgroup` | Host metric paths |
| `PERTISK_INTERVAL_SECONDS` | `15` | Collection interval |
| `PERTISK_KUBERNETES` | `false` | Discover pods and annotated metrics endpoints from inside Kubernetes |
| `PERTISK_SCRAPE_TARGETS` | `[]` | JSON array such as `[{"url":"http://127.0.0.1:9090/metrics"}]` |
| `PERTISK_DEMO` | `false` | Generate synthetic telemetry |

Annotate application pods with `prometheus.io/scrape: "true"`, `prometheus.io/port`, and `prometheus.io/path` to enable scraping. The performance page expects `http_requests_total` and `http_request_duration_seconds_bucket` metrics.

## Tests

```sh
make test
make lint
cd web && npm run typecheck && npm run lint && npm test
```

See [tasks/progress.md](tasks/progress.md) for implementation status.
