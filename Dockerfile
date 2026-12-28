# syntax=docker/dockerfile:1

FROM node:22-trixie-slim AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci
COPY web/ ./
RUN npm run build && test -f dist/index.html

FROM rust:1-trixie AS rust
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
ARG TARGETARCH
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=pertisk-target-${TARGETARCH},target=/src/target,sharing=locked \
    cargo build --release --locked -p pertisk-server -p pertisk-agent \
    && mkdir -p /out \
    && cp /src/target/release/pertisk-server /src/target/release/pertisk-agent /out/ \
    && strip /out/pertisk-server /out/pertisk-agent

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
