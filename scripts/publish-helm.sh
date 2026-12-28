#!/usr/bin/env bash
# Package and publish the monitoring chart to the Pertisk chart repository.
# Authentication: HELM_CHART_TOKEN, or HELM_USER and HELM_PASSWORD.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHART="$ROOT/deploy/helm/pertisk-monitoring"
REPO_URL="${HELM_CHART_REPO_URL:-https://charts.tools.thaidevops.co}"
REPO_URL="${REPO_URL%/}"
if [ -z "${VERSION:-}" ]; then
  VERSION="$(python3 "$ROOT/scripts/version.py")"
  VERSION="${VERSION:-$(awk '/^version:/ {print $2; exit}' "$CHART/Chart.yaml")}"
fi
VERSION="${VERSION#v}"
RELEASE_DIR="${RELEASE_DIR:-$ROOT/dist}"

if [[ "${PACKAGE_ONLY:-0}" != 1 && -z "${HELM_CHART_TOKEN:-}" ]]; then
  if [[ -z "${HELM_USER:-}" || -z "${HELM_PASSWORD:-}" ]]; then
    echo "Set HELM_CHART_TOKEN or HELM_USER and HELM_PASSWORD" >&2
    exit 1
  fi
fi

helm lint "$CHART"
helm template pertisk-monitoring "$CHART" --namespace pertisk-monitoring >/dev/null

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

IMAGE_TAG="${IMAGE_TAG:-$VERSION}"
IMAGE_TAG="${IMAGE_TAG#v}"

if [[ -n "${IMAGE_REPOSITORY:-}" || -n "${IMAGE_TAG:-}" ]]; then
  cp -R "$CHART" "$WORK/pertisk-monitoring"
  CHART="$WORK/pertisk-monitoring"
  python3 - "$CHART/values.yaml" <<'PY'
import json, os, sys
from pathlib import Path

path = Path(sys.argv[1])
lines = path.read_text().splitlines(keepends=True)
overrides = {
    "repository": os.environ.get("IMAGE_REPOSITORY"),
    "tag": os.environ.get("IMAGE_TAG"),
}
in_image = False
for i, line in enumerate(lines):
    if line.startswith("image:"):
        in_image = True
        continue
    if in_image and line.strip() and not line[0].isspace() and not line.startswith("#"):
        break
    if in_image:
        for key, value in overrides.items():
            if value and line.startswith(f"  {key}:"):
                lines[i] = f"  {key}: {json.dumps(value)}\n"
path.write_text("".join(lines))
PY
fi

APP_VERSION="${APP_VERSION:-$VERSION}"
if [[ -n "${APP_VERSION:-}" ]]; then
  helm package "$CHART" --version "$VERSION" --app-version "$APP_VERSION" --destination "$WORK"
else
  helm package "$CHART" --version "$VERSION" --destination "$WORK"
fi
ARCHIVE="$WORK/pertisk-monitoring-${VERSION}.tgz"
mkdir -p "$RELEASE_DIR"
cp "$ARCHIVE" "$RELEASE_DIR/"
echo "Packaged: $RELEASE_DIR/$(basename "$ARCHIVE")"

if [[ "${PACKAGE_ONLY:-0}" == 1 ]]; then
  exit 0
fi

TOKEN="${HELM_CHART_TOKEN:-}"
if [[ -z "$TOKEN" ]]; then
  python3 -c 'import json,os; print(json.dumps({"username":os.environ["HELM_USER"],"password":os.environ["HELM_PASSWORD"]}))' |
    curl -fsS --max-time 30 -X POST "$REPO_URL/api/auth/login" \
      -H 'Content-Type: application/json' --data-binary @- > "$WORK/login.json"
  TOKEN="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("token",""))' "$WORK/login.json")"
  if [[ -z "$TOKEN" ]]; then
    echo "Failed to obtain chart repository authentication token" >&2
    exit 1
  fi
fi

printf 'Authorization: Bearer %s\n' "$TOKEN" > "$WORK/auth-header"
STATUS="$(curl -sS --max-time 60 -o "$WORK/upload.json" -w '%{http_code}' \
  -X POST "$REPO_URL/api/charts" \
  -H "@$WORK/auth-header" \
  -F "chart=@$ARCHIVE")"
if [[ "$STATUS" -lt 200 || "$STATUS" -ge 300 ]]; then
  echo "Upload failed (HTTP $STATUS):" >&2
  cat "$WORK/upload.json" >&2
  echo >&2
  exit 1
fi

cat "$WORK/upload.json"
echo
echo "Published pertisk-monitoring $VERSION to $REPO_URL"
