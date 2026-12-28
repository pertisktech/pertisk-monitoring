# syntax=docker/dockerfile:1

FROM --platform=$BUILDPLATFORM node:22-trixie-slim AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci
COPY web/ ./
ARG VERSION=dev
RUN PERTISK_BUILD_VERSION="$VERSION" npm run build && test -f dist/index.html

FROM --platform=$BUILDPLATFORM rust:1-trixie AS rust
WORKDIR /src
ARG TARGETARCH
ARG BUILDARCH
RUN set -eux; \
    if [ -n "$TARGETARCH" ] && [ -n "$BUILDARCH" ] && [ "$TARGETARCH" != "$BUILDARCH" ]; then \
      case "$TARGETARCH" in \
        amd64) triple=x86_64-unknown-linux-gnu; compiler=x86_64-linux-gnu; libc=libc6-dev-amd64-cross ;; \
        arm64) triple=aarch64-unknown-linux-gnu; compiler=aarch64-linux-gnu; libc=libc6-dev-arm64-cross ;; \
        *) echo "Unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
      esac; \
      apt-get update; \
      apt-get install -y --no-install-recommends "gcc-$compiler" "$libc"; \
      rm -rf /var/lib/apt/lists/*; \
      rustup target add "$triple"; \
    fi

COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
ARG CARGO_BUILD_JOBS
ARG VERSION=dev
ENV PERTISK_BUILD_VERSION=$VERSION
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=pertisk-target-${TARGETARCH},target=/src/target,sharing=locked \
    set -eux; \
    output=/src/target/release; \
    stripper=strip; \
    set --; \
    if [ -n "$TARGETARCH" ] && [ -n "$BUILDARCH" ] && [ "$TARGETARCH" != "$BUILDARCH" ]; then \
      case "$TARGETARCH" in \
        amd64) triple=x86_64-unknown-linux-gnu; compiler=x86_64-linux-gnu ;; \
        arm64) triple=aarch64-unknown-linux-gnu; compiler=aarch64-linux-gnu ;; \
        *) echo "Unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
      esac; \
      key=$(echo "$triple" | tr '-' '_'); \
      upper=$(echo "$key" | tr '[:lower:]' '[:upper:]'); \
      export "CC_$key=$compiler-gcc" "AR_$key=$compiler-ar" "CARGO_TARGET_${upper}_LINKER=$compiler-gcc"; \
      output="/src/target/$triple/release"; \
      stripper="$compiler-strip"; \
      set -- --target "$triple"; \
    fi; \
    cargo build --release --locked -p pertisk-server -p pertisk-agent "$@"; \
    mkdir -p /out; \
    cp "$output/pertisk-server" "$output/pertisk-agent" /out/; \
    "$stripper" /out/pertisk-server /out/pertisk-agent

FROM debian:trixie-slim AS runtime
ARG VERSION=dev
ARG REVISION=unknown
LABEL org.opencontainers.image.title="Pertisk Monitoring" \
      org.opencontainers.image.description="Pertisk Monitoring server, dashboard, and collection agent" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}"
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 pertisk \
    && useradd --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin pertisk \
    && mkdir -p /data /app/web \
    && chown 10001:10001 /data
COPY --from=rust /out/pertisk-server /out/pertisk-agent /usr/local/bin/
COPY --from=web /src/web/dist /app/web
COPY --chmod=755 <<'EOF' /usr/local/bin/pertisk-server-entrypoint
#!/bin/sh
export PERTISK_LISTEN="${PERTISK_LISTEN:-0.0.0.0:8443}"
export PERTISK_WEB_DIR="${PERTISK_WEB_DIR:-/app/web}"
exec /usr/local/bin/pertisk-server "$@"
EOF
ENV PERTISK_DATA_DIR=/data
WORKDIR /app
USER 10001:10001
EXPOSE 8443/tcp 8443/udp
ENTRYPOINT ["/usr/local/bin/pertisk-server-entrypoint"]

FROM runtime AS agent
ENV PERTISK_DATA_DIR=/data
ENTRYPOINT ["/usr/local/bin/pertisk-agent"]

# The default image contains both binaries; the Helm chart selects the agent binary explicitly.
FROM runtime AS server
