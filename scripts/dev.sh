#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

mkdir -p .data/tls
if [[ ! -f .data/tls/cert.pem ]]; then
  openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout .data/tls/key.pem -out .data/tls/cert.pem -days 30 \
    -subj /CN=localhost -addext 'subjectAltName=DNS:localhost,IP:127.0.0.1' 2>/dev/null
fi
if [[ ! -f .data/ingest-token ]]; then
  (umask 077; openssl rand -hex 32 > .data/ingest-token)
fi

bin="${CARGO_TARGET_DIR:-target}/debug"
if [[ ! -x "$bin/pertisk-server" ]]; then
  echo "Build the backend first with cargo build --workspace." >&2
  exit 1
fi

export PERTISK_INGEST_TOKEN
PERTISK_INGEST_TOKEN="$(cat .data/ingest-token)"

PERTISK_LISTEN=127.0.0.1:8443 \
PERTISK_TLS_CERT="$PWD/.data/tls/cert.pem" \
PERTISK_TLS_KEY="$PWD/.data/tls/key.pem" \
PERTISK_GREPTIME_URL="${PERTISK_GREPTIME_URL:-http://127.0.0.1:14000}" \
  "$bin/pertisk-server" &
server=$!

agent=""
cleanup() {
  kill "$server" 2>/dev/null || true
  if [[ -n "$agent" ]]; then kill "$agent" 2>/dev/null || true; fi
  wait || true
}
trap cleanup EXIT INT TERM

for _ in $(seq 1 50); do
  if curl -fsS --cacert .data/tls/cert.pem https://localhost:8443/health/live >/dev/null 2>&1; then
    break
  fi
  if ! kill -0 "$server" 2>/dev/null; then exit 1; fi
  sleep 0.2
done

PERTISK_SERVER_URL=https://localhost:8443 \
PERTISK_CA_CERT="$PWD/.data/tls/cert.pem" \
PERTISK_DEMO="${PERTISK_DEMO:-true}" \
PERTISK_INTERVAL_SECONDS=3 \
PERTISK_NODE_NAME=demo-node \
  "$bin/pertisk-agent" &
agent=$!

wait "$server"
