#!/usr/bin/env bash
# Build the monitoring image and optionally push it.
# PUSH=1 ./scripts/build-image.sh 0.1.2
# Harbor can reject BuildKit blob uploads, so push each platform through Docker.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if [ -z "${VERSION:-}" ]; then
  if [ -n "${1:-}" ]; then
    VERSION="$1"
  else
    VERSION="$(python3 "$ROOT/scripts/version.py")"
    VERSION="${VERSION:-dev}"
  fi
fi
VERSION="${VERSION#v}"
IMAGE="${IMAGE:-registry.tools.thaidevops.co/pertisk-tech/pertisk-monitoring}"
PUSH="${PUSH:-0}"
PLATFORMS="${PLATFORMS:-}"
BUILDER_NAME="${BUILDER_NAME:-pertisk-monitoring}"
ARCHIVE_DIR="${ARCHIVE_DIR:-}"
REVISION="${REVISION:-$(git rev-parse HEAD 2>/dev/null || echo unknown)}"
PUSH_RETRIES="${PUSH_RETRIES:-5}"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4)}"

export DOCKER_BUILDKIT=1
export BUILDX_NO_DEFAULT_ATTESTATIONS=1

case "$(uname -m)" in
  x86_64|amd64) native=linux/amd64 ;;
  aarch64|arm64) native=linux/arm64 ;;
  *) echo "Unsupported native architecture: $(uname -m)" >&2; exit 1 ;;
esac

if [ -z "$PLATFORMS" ]; then
  if [ "$PUSH" = 1 ]; then
    PLATFORMS=linux/amd64,linux/arm64
  else
    PLATFORMS="$native"
  fi
fi

IFS=',' read -r -a platform_list <<< "$PLATFORMS"
for platform in "${platform_list[@]}"; do
  case "$platform" in
    linux/amd64|linux/arm64) ;;
    *) echo "Unsupported platform: $platform" >&2; exit 1 ;;
  esac
done
if [ "$PUSH" != 1 ] && [ "${#platform_list[@]}" -gt 1 ]; then
  echo "Building multiple platforms requires PUSH=1" >&2
  exit 1
fi

WORK="$(mktemp -d)"
container=""
cleanup() {
  if [ -n "$container" ]; then
    docker rm "$container" >/dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

retry() {
  local attempt=1 delay=2
  until "$@"; do
    if [ "$attempt" -ge "$PUSH_RETRIES" ]; then
      echo "Command failed after $attempt attempts: $*" >&2
      return 1
    fi
    echo "Attempt $attempt/$PUSH_RETRIES failed: $*" >&2
    sleep "$delay"
    attempt=$((attempt + 1))
    delay=$((delay * 2))
  done
}

if ! docker buildx inspect "$BUILDER_NAME" >/dev/null 2>&1; then
  docker buildx create --name "$BUILDER_NAME" --driver docker-container --bootstrap
fi

archive_image() {
  local ref="$1" arch="$2"
  local package="pertisk-monitoring-$VERSION-linux-$arch"
  mkdir -p "$WORK/$package" "$ARCHIVE_DIR"
  container="$(docker create "$ref")"
  docker cp "$container:/usr/local/bin/pertisk-server" "$WORK/$package/"
  docker cp "$container:/usr/local/bin/pertisk-agent" "$WORK/$package/"
  docker cp "$container:/app/web" "$WORK/$package/web"
  docker rm "$container" >/dev/null
  container=""
  cp README.md "$WORK/$package/"
  tar -C "$WORK" -czf "$ARCHIVE_DIR/$package.tar.gz" "$package"
}

refs=()
for platform in "${platform_list[@]}"; do
  arch="${platform#linux/}"
  ref="$IMAGE:$VERSION-$arch"
  if [ "$PUSH" != 1 ]; then
    ref="$IMAGE:$VERSION"
  fi
  echo "Building $platform -> $ref"
  docker buildx build --builder "$BUILDER_NAME" --platform "$platform" \
    --target server -f "$ROOT/Dockerfile" \
    --cache-from "type=registry,ref=$IMAGE:buildcache-$arch" \
    --cache-from "type=registry,ref=$IMAGE:latest" \
    --build-arg "VERSION=$VERSION" \
    --build-arg "REVISION=$REVISION" \
    --build-arg "CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS" \
    --label "org.opencontainers.image.source=${GITHUB_SERVER_URL:-https://github.com}/${GITHUB_REPOSITORY:-pertisktech/pertisk-monitoring}" \
    --provenance=false --sbom=false \
    -t "$ref" \
    --output "type=docker,dest=$WORK/image.tar" \
    .
  docker load -i "$WORK/image.tar"
  rm -f "$WORK/image.tar"

  if [ -n "$ARCHIVE_DIR" ]; then
    archive_image "$ref" "$arch"
  fi
  if [ "$PUSH" = 1 ]; then
    retry docker push "$ref"
    digest="$(docker buildx imagetools inspect "$ref" --format '{{json .Manifest.Digest}}' | tr -d '"')"
    [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "Invalid digest for $ref" >&2; exit 1; }
    refs+=("$IMAGE@$digest")
  fi
done

if [ "$PUSH" = 1 ]; then
  retry docker buildx imagetools create -t "$IMAGE:$VERSION" -t "$IMAGE:v$VERSION" "${refs[@]}"
  if [[ "$VERSION" != *-* ]]; then
    retry docker buildx imagetools create -t "$IMAGE:latest" "${refs[@]}"
  fi
  docker buildx imagetools inspect "$IMAGE:$VERSION"
else
  echo "Built locally: $IMAGE:$VERSION"
fi
