# Pertisk Monitoring

Kubernetes monitoring and logging with a Rust API, Rust collection agents, GreptimeDB, and a React dashboard based on Spanline.

## Architecture

Agents run on each Kubernetes node and collect container logs, hardware metrics, container metrics, and annotated application metrics. They buffer compressed batches on disk and send them to the server over HTTP/3, falling back to HTTPS over HTTP/2 or HTTP/1.1 when UDP is unavailable. The server watches the Kubernetes API, evaluates alerts, and serves the React dashboard. GreptimeDB stores logs, metrics, and events; redb stores users, dashboards, and settings.

For a complete local Kubernetes installation, run `scripts/kind.sh up`. See [deployment documentation](docs/deployment.md) for Helm installation and [operations documentation](docs/operations.md) for notifications, backups, and restore.

## Install a release

Install the published Helm chart and container image:

```sh
VERSION="$(python3 scripts/version.py)"
helm repo add pertisk https://charts.tools.thaidevops.co --force-update
helm repo update pertisk
helm --kubeconfig "$MONITORING_KUBECONFIG" --kube-context "$MONITORING_CONTEXT" \
  upgrade --install pertisk-monitoring pertisk/pertisk-monitoring \
  --version "$VERSION" --namespace pertisk-monitoring --create-namespace \
  --wait --timeout 10m
```

Set `MONITORING_KUBECONFIG` and `MONITORING_CONTEXT` to the target cluster. Release images support linux/amd64 and linux/arm64. See [deployment documentation](docs/deployment.md#install-with-helm) for retrieving the administrator setup token and CA certificate.

Downloadable server and agent binaries are available from [GitHub releases](https://github.com/pertisktech/pertisk-monitoring/releases). Verify downloaded files with `sha256sum -c SHA256SUMS` on Linux or `shasum -a 256 -c SHA256SUMS` on macOS.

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

Additional ingestion tokens can be created on the Settings page. See [operations documentation](docs/operations.md) for retention, storage, notification, and backup settings.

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
| `PERTISK_SPOOL_MAX_BYTES` | `67108864` | Maximum disk spool size in bytes |
| `PERTISK_LOG_SOURCE` | `file` | `file`, `api`, or `auto`; API modes require `PERTISK_KUBERNETES=true` and access to `pods/log` |
| `PERTISK_LOG_REDACT` | None | Additional sensitive fields, as a comma-separated list or JSON array; a JSON object can contain `fields` and `patterns` |
| `PERTISK_LOG_MULTILINE` | `off` | `stacktrace`, `start:<pattern>`, or `continue:<pattern>` |
| `PERTISK_LOG_MULTILINE_TIMEOUT_SECONDS` | `5` | Time before an incomplete multiline entry is emitted |
| `PERTISK_GPU_URL` | None | DCGM exporter metrics URL |
| `PERTISK_SCRAPE_TIMEOUT_SECONDS` | `5` | Application metrics scrape timeout, up to 60 seconds |

Annotate application pods with `prometheus.io/scrape: "true"`, `prometheus.io/port`, and `prometheus.io/path` to enable scraping. The performance page expects `http_requests_total` and `http_request_duration_seconds_bucket` metrics.

## Using the dashboard

- **Overview, Nodes, and Hardware** show cluster health and resource usage.
- **Workloads & pods** links resources to related pods, logs, and events. Enable **Show deleted resources** to inspect recently deleted resources.
- The log explorer searches historical logs, shows surrounding entries, saves searches, and streams live logs.
- Drag across a metric chart to select a time range and inspect related logs and events.
- Custom dashboards support widget editing, resizing, sharing, duplication, and JSON import and export.
- Alert rules monitor metrics, log counts, and missing agents. Silences temporarily suppress notifications.

## API

The OpenAPI contract is available at `/api/v1/openapi.json` and in [docs/openapi.json](docs/openapi.json). After changing the API, run `node scripts/generate-api.mjs` to regenerate the contract and `web/src/lib/generated-api.ts`.

## Tests

```sh
make test
make lint
node scripts/generate-api.mjs --check
cd web && npm run typecheck && npm run lint && npm test
```

Set `PERTISK_TEST_GREPTIME_URL` to a disposable GreptimeDB instance to run storage integration tests. The [saved CI workflow](.github/workflows/ci.yml-backups) also configures separate databases for backup and restore tests.

To measure ingestion throughput on a test server, set `PERTISK_INGEST_TOKEN` and run `python3 scripts/load-test.py --url https://localhost:8443 --ca-cert .data/tls/cert.pem`. Add `--duration 180 --rate 2000` to send approximately 2,000 records per second for three minutes. Set `PERTISK_SESSION_COOKIE` to a dashboard session cookie to measure concurrent log and metric queries. Add `--mix target` to send one log per two metrics; for example, `--duration 180 --rate 30000 --batch-size 3000 --concurrency 12 --mix target` targets 10,000 logs and 20,000 metrics per second.

To run an isolated endurance test on macOS or Linux with Docker, build the release binaries and run:

```sh
cargo build --release --locked -p pertisk-server -p pertisk-agent
python3 scripts/test-endurance.py --duration 900 --rate 2000
python3 scripts/test-endurance.py --duration 900 --rate 30000 --batch-size 3000 \
  --concurrency 8 --database-cpus 2 --database-memory-mb 4096 --max-server-memory-mb 2048
```

The test starts local server and agent processes and a disposable GreptimeDB container with persistent storage and synchronous WAL writes. It sends logs, metrics, and events while querying the API and reading live logs. One agent uses HTTP/3 and another uses HTTPS fallback. After each of three load phases, the test forcibly stops the server, the database, and finally both, then verifies stored telemetry, the administrator session, dashboard metadata, and agent recovery. Resource samples, process logs, and a JSON report are saved in `.data/endurance/`. The test removes its containers, volume, and processes when it finishes.

To run the browser matrix, install Playwright and its Chromium browser, then run:

```sh
PERTISK_BROWSER_URL=https://localhost:18443 \
PERTISK_BROWSER_CREDENTIALS=.data/kind/test-admin.json \
node scripts/test-browser.cjs
```

The credentials file contains `username` and `password`. The test visits every dashboard page on desktop and mobile in both themes and searches for the local sample logs. Set `PERTISK_BROWSER_SEARCH` to text present in the logs when testing another environment. Set `PERTISK_BROWSER_ENGINES=chromium,firefox,webkit` to test additional engines. For a local server with a self-signed certificate, set `PERTISK_BROWSER_IGNORE_HTTPS_ERRORS=1`. Screenshots and results are saved in `.data/browser`.

See [CHANGELOG.md](CHANGELOG.md) for release notes and [tasks/progress.md](tasks/progress.md) for implementation status.
