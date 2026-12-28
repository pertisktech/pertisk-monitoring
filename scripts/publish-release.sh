#!/usr/bin/env bash
# Create or update a GitHub release and attach release artifacts.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

: "${VERSION:?VERSION required}"
: "${TAG:?TAG required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY required}"
IMAGE="${IMAGE:-registry.tools.thaidevops.co/pertisk-tech/pertisk-monitoring}"
HELM_CHART_REPO_URL="${HELM_CHART_REPO_URL:-https://charts.tools.thaidevops.co}"
RELEASE_DIR="${RELEASE_DIR:-$ROOT/dist/release}"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if ! command -v gh >/dev/null 2>&1; then
  version=2.86.0
  case "$(uname -m)" in
    x86_64|amd64) arch=amd64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) echo "Unsupported architecture for GitHub CLI" >&2; exit 1 ;;
  esac
  curl -fsSL "https://github.com/cli/cli/releases/download/v${version}/gh_${version}_linux_${arch}.tar.gz" -o "$WORK/gh.tgz"
  tar -xzf "$WORK/gh.tgz" -C "$WORK"
  export PATH="$WORK/gh_${version}_linux_${arch}/bin:$PATH"
fi

cd "$RELEASE_DIR"
test -f "pertisk-monitoring-$VERSION.tgz"
test -f "pertisk-monitoring-$VERSION-linux-amd64.tar.gz"
test -f "pertisk-monitoring-$VERSION-linux-arm64.tar.gz"
sha256sum "pertisk-monitoring-$VERSION.tgz" \
  "pertisk-monitoring-$VERSION-linux-amd64.tar.gz" \
  "pertisk-monitoring-$VERSION-linux-arm64.tar.gz" > SHA256SUMS

cat > "$WORK/notes.md" <<EOF
pertisk-monitoring ${VERSION}

Image: \`${IMAGE}:${VERSION}\`
Chart: \`pertisk-monitoring-${VERSION}.tgz\`
Helm repo: ${HELM_CHART_REPO_URL}
EOF

assets=(
  "pertisk-monitoring-$VERSION.tgz"
  "pertisk-monitoring-$VERSION-linux-amd64.tar.gz"
  "pertisk-monitoring-$VERSION-linux-arm64.tar.gz"
  SHA256SUMS
)

if gh release view "$TAG" --repo "$GITHUB_REPOSITORY" >/dev/null 2>&1; then
  gh release upload "$TAG" "${assets[@]}" --repo "$GITHUB_REPOSITORY" --clobber
else
  args=(--repo "$GITHUB_REPOSITORY" --verify-tag --title "$TAG" --notes-file "$WORK/notes.md")
  if [[ "$VERSION" == *-* ]]; then
    args+=(--prerelease)
  fi
  gh release create "$TAG" "${assets[@]}" "${args[@]}"
fi
