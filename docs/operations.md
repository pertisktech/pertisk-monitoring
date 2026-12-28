# Operations

## Storage and monitoring configuration

| Variable | Default | Description |
| --- | --- | --- |
| `PERTISK_SETUP_TOKEN` | Generated | Token required to create the first administrator |
| `PERTISK_LOG_RETENTION_DAYS` | `7` | Log retention |
| `PERTISK_METRIC_RETENTION_DAYS` | `15` | Raw metric retention |
| `PERTISK_EVENT_RETENTION_DAYS` | `14` | Kubernetes event retention |
| `PERTISK_ROLLUP_RETENTION_DAYS` | `90` | One-minute metric rollup retention |
| `PERTISK_ROLLUP_INTERVAL_SECONDS` | `60` | Interval between rollup jobs |
| `PERTISK_GREPTIME_RETRIES` | `3` | Database request retries, from 0 to 10 |
| `PERTISK_GREPTIME_TIMEOUT_SECONDS` | `20` | Database request timeout |
| `PERTISK_GREPTIME_DATA_DIR` | None | Existing local path to the GreptimeDB data directory, for monitoring its free disk space |
| `PERTISK_GREPTIME_DISK_URL` | None | URL of a remote disk monitor, such as `http://database:4010/disk`; requires the GreptimeDB password shared with that monitor |
| `PERTISK_MIN_FREE_DISK_MB` | `256` | Free space below which the server rejects new ingestion |
| `PERTISK_BACKUP_DIR` | `<PERTISK_DATA_DIR>/backups` | Backup directory |
| `PERTISK_BACKUP_TIMEOUT_SECONDS` | `30` | Time allowed to pause storage operations before starting a backup |
| `PERTISK_METRICS_TOKEN` | None | Bearer token for scraping `/metrics`, at least 16 characters |

The server reuses HTTP connections to GreptimeDB through its HTTP client pool. It stores raw telemetry in `pertisk_logs`, `pertisk_metrics`, and `pertisk_events`, PromQL-compatible metrics in `pertisk_prom_metrics`, and one-minute aggregates in `pertisk_metrics_1m`.

Automatic metric queries use one-minute rollups for ranges longer than six hours, ranges older than raw metric retention, and ranges of at least 15 minutes containing more than 100,000 rolled-up metric samples. Partial minutes and the most recent data are read from raw metrics. API clients can set `source` to `raw` or `rollup` to choose a source explicitly.

A scheduled Rust job creates rollups. This keeps rollup creation under the same coordination used for backups and lets the job process late data. GreptimeDB Flow can compute incremental aggregates inside the database, but it would require separate coordination with backup and restore.

The dashboard reports server disk usage and GreptimeDB table storage. In Kubernetes, the server and GreptimeDB use separate volumes that may be attached to different nodes. The server therefore reads database storage statistics through SQL rather than mounting the database volume.

The Helm chart runs an authenticated disk monitor alongside the bundled GreptimeDB container. It mounts the database volume read-only and reports free space to the server every two seconds. The server rejects ingestion with HTTP 503 when either volume has less than `PERTISK_MIN_FREE_DISK_MB` free, and resumes when space is freed. If the remote disk monitor remains unavailable for 15 seconds, the server also rejects ingestion. Set `greptimedb.diskMonitor.enabled: false` to disable this sidecar.

Test disk protection with disposable Docker containers and bounded filesystems:

```sh
python3 scripts/test-disk.py --image pertisk-monitoring:local
python3 scripts/test-disk.py --image pertisk-monitoring:local --filesystem ext4
```

The default test uses tmpfs. The `ext4` test creates bounded filesystems in disk image files and checks that data and the administrator session survive forced restarts. It requires a local Linux Docker engine that supports privileged containers and loop mounts.

`/metrics` accepts `PERTISK_METRICS_TOKEN` as a bearer token or an administrator session.

## Notifications

| Variable | Default | Description |
| --- | --- | --- |
| `PERTISK_ALERT_WEBHOOK` | None | HTTP or HTTPS webhook URL |
| `PERTISK_ALERT_WEBHOOK_TOKEN` | None | Bearer token sent to the webhook |
| `PERTISK_ALERT_SLACK_WEBHOOK` | None | Slack incoming webhook URL |
| `PERTISK_SMTP_HOST` | None | SMTP server; enables email |
| `PERTISK_SMTP_TLS` | `starttls` | `starttls`, `tls`, or `none`; authenticated SMTP requires TLS |
| `PERTISK_SMTP_PORT` | `587`, `465`, or `25` | Depends on the TLS mode |
| `PERTISK_SMTP_USER`, `PERTISK_SMTP_PASSWORD` | None | SMTP credentials |
| `PERTISK_SMTP_FROM` | None | Sender address |
| `PERTISK_SMTP_TO` | None | Comma-separated recipient addresses |
| `PERTISK_NOTIFICATION_RETRIES` | `3` | Delivery retries, from 0 to 10 |

Webhook URLs, webhook tokens, Slack URLs, SMTP credentials, database credentials, and the metrics token can be read from files by appending `_FILE` to the variable name, for example `PERTISK_SMTP_PASSWORD_FILE`. Set either the direct value or the file value.

In Helm, pass additional settings through `server.extraEnv` and reference Kubernetes Secrets for sensitive values:

```yaml
server:
  extraEnv:
    - name: PERTISK_ALERT_SLACK_WEBHOOK
      valueFrom:
        secretKeyRef:
          name: monitoring-notifications
          key: slack-webhook
    - name: PERTISK_SMTP_HOST
      value: smtp.example.com
    - name: PERTISK_SMTP_FROM
      value: monitoring@example.com
    - name: PERTISK_SMTP_TO
      value: oncall@example.com
```

The default Helm notification egress policy allows TCP ports 80, 443, 465, and 587. Add any custom notification ports to `networkPolicy.serverNotificationEgress`.

Administrators can send test notifications and review delivery history in the dashboard. Alerts send notifications when they fire and when they resolve.

## Backup

Create and verify backups as an administrator from the dashboard, or use the API:

- `POST /api/v1/backups` creates a backup.
- `GET /api/v1/backups` lists backups.
- `POST /api/v1/backups/{id}/verify` verifies checksums.

The server pauses storage operations while it exports GreptimeDB telemetry and redb metadata into a consistent backup. Agents retry ingestion that is temporarily rejected. Backups contain user password hashes and other application metadata, so store copies in a restricted location.

Copy a backup from the local kind installation:

```sh
kubectl --kubeconfig "$PWD/.data/kind/kubeconfig" --context kind-pertisk-monitoring \
  -n pertisk-monitoring cp pertisk-monitoring-server-0:/data/backups/<backup-id> ./backup -c server
```

Verify the copied backup:

```sh
pertisk-server verify-backup ./backup
```

## Restore

Restore requires an empty metadata directory and an empty GreptimeDB instance. Keep the original installation until the restored installation has been checked.

1. Stop the server that uses the destination data directory.
2. Start a new, empty GreptimeDB instance for the destination.
3. Restore the backup:

```sh
PERTISK_DATA_DIR=/var/lib/pertisk-restored \
PERTISK_GREPTIME_URL=http://127.0.0.1:4000 \
pertisk-server restore ./backup
```

4. Start the server with the same destination data directory and database.
5. Sign in with an existing account and check dashboards, logs, and metrics. Previous user sessions are discarded during restore.

For Kubernetes, deploy a fresh release in a separate namespace with its agents disabled. Stop the new server before running the restore command. A one-off restore pod must mount the new server's persistent volume and the backup, run as the same user, and be allowed by NetworkPolicies to reach GreptimeDB. Alternatively, restore locally against a port-forwarded new database and copy the resulting metadata into the new server volume while the server is stopped.

## Upgrades

Create and verify a backup before upgrading. Upgrade the server and agents together using the same release version. If an upgrade must be reversed, restore the pre-upgrade backup into a fresh installation.
