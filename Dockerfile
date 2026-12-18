# syntax=docker/dockerfile:1.7

# The server and Next.js stages are independent, so BuildKit builds them in parallel.
# No apt-get and no `curl | sh`: tools come from pinned official images, and cargo/bun caches
# live in cache mounts so warm rebuilds only recompile what changed.

# Must stay on the same bun minor as the bun that writes bun.lock.
ARG BUN_VERSION=1.4.5
# `dist`: fat LTO + 1 codegen unit (max throughput). `release`: thin LTO, about half the build time.
ARG CARGO_PROFILE=dist
# Extra server features: `http2` (h2c), `tls` (HTTPS), `http3` (HTTPS + QUIC).
ARG CARGO_FEATURES=

# ---- Server binary
FROM rust:slim-trixie AS server
ARG CARGO_PROFILE
ARG CARGO_FEATURES
WORKDIR /app
ENV CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=always
RUN --mount=type=bind,source=Cargo.toml,target=Cargo.toml \
    --mount=type=bind,source=Cargo.lock,target=Cargo.lock \
    --mount=type=bind,source=crates,target=crates \
    --mount=type=cache,id=caldav-ics-sync-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=caldav-ics-sync-server-target,target=/app/target \
    cargo build --locked --profile "${CARGO_PROFILE}" -p caldav-ics-sync-server --bin server \
      --features "${CARGO_FEATURES}" \
    && cp "target/${CARGO_PROFILE}/server" /usr/local/bin/server

# ---- Next.js standalone build
FROM oven/bun:${BUN_VERSION} AS web
WORKDIR /app
# Not a glob: `bun install --frozen-lockfile` silently re-resolves everything when the lockfile
# is absent, so a missing bun.lock must fail the build. `dependencies` hold everything
# `next build` needs; devDependencies (lint, format, OpenAPI codegen) are skipped.
COPY package.json bun.lock ./
RUN --mount=type=cache,id=caldav-ics-sync-bun,target=/root/.bun/install/cache \
    bun install --frozen-lockfile --production
COPY next.config.js postcss.config.js tsconfig.json ./
COPY app ./app
COPY public ./public
ENV NEXT_TELEMETRY_DISABLED=1
RUN bun x next build

# ---- Minimal runtime
FROM debian:trixie-slim
WORKDIR /app

RUN groupadd --system appuser && useradd --system --gid appuser --home /app appuser

# Bun runs Next.js and the healthcheck; CA roots (for HTTPS to CalDAV servers and ICS feeds)
# come from the bun image (no apt-get).
COPY --from=web /usr/local/bin/bun /usr/local/bin/bun
COPY --from=web /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt

ENV NODE_ENV=production
ENV NEXT_TELEMETRY_DISABLED=1
ENV APP_MODE=full
ENV SERVER_HOST=0.0.0.0
ENV SERVER_PORT=6765
ENV PORT=6766
ENV DATA_DIR=/data

COPY --from=web --chown=appuser:appuser /app/.next/standalone ./
COPY --from=web --chown=appuser:appuser /app/.next/static ./.next/static
COPY --from=web --chown=appuser:appuser /app/public ./public
COPY --from=server --chown=appuser:appuser /usr/local/bin/server /app/server

RUN mkdir -p /data && chown appuser:appuser /data

COPY --chmod=755 <<'EOF' /app/start.sh
#!/bin/sh
set -e

# Started as root (the default): hand the data directory to appuser, then drop privileges.
# Volumes written by older images, which ran everything as root, keep working.
if [ "$(id -u)" = "0" ]; then
    mkdir -p "$DATA_DIR"
    find "$DATA_DIR" \! -user appuser -exec chown appuser:appuser {} +
    exec setpriv --reuid=appuser --regid=appuser --init-groups "$0" "$@"
fi

# Next.js only listens on loopback, so it is reachable through the Rust proxy alone.
export HOSTNAME="${FRONTEND_HOST:-127.0.0.1}"

if [ "$APP_MODE" = "api-only" ]; then
    exec ./server
fi

bun server.js &
NEXT_PID=$!
# Give Next.js a moment to bind before the Rust server starts proxying to it.
sleep 1
./server &
SERVER_PID=$!
# Forward `docker stop` to both, so the server drains requests instead of being killed.
trap 'kill -TERM "$SERVER_PID" "$NEXT_PID" 2>/dev/null' TERM INT
set +e
wait "$SERVER_PID"
status=$?
# A trapped signal interrupts `wait` (status > 128): wait again for the graceful shutdown.
if [ "$status" -gt 128 ] && kill -0 "$SERVER_PID" 2>/dev/null; then
    wait "$SERVER_PID"
    status=$?
fi
kill "$NEXT_PID" 2>/dev/null
exit "$status"
EOF

VOLUME ["/data"]

EXPOSE 6765
# HTTP/3 (QUIC) when built with CARGO_FEATURES=http3 and run with TLS_CERT/TLS_KEY
EXPOSE 6765/udp

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["bun", "-e", "fetch('http://127.0.0.1:' + (process.env.SERVER_PORT || 6765) + '/api/health').then(r => process.exit(r.ok ? 0 : 1), () => process.exit(1))"]

CMD ["/app/start.sh"]
