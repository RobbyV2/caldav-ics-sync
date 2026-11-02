# Stage 1: Build the Rust Backend
# Must be new enough for the dependency tree's toolchain requirements, which move with
# dependency bumps: libsqlite3-sys (via rusqlite) needs the stabilized `cfg_select`.
# Track stable like CI and the upstream template.
FROM rust:slim-trixie AS rust-builder
WORKDIR /app
# curl is a build-time requirement of utoipa-swagger-ui, whose build script downloads
# the Swagger UI bundle and shells out to curl to do it.
RUN apt-get update && apt-get install -y pkg-config libssl-dev curl && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY src ./src

RUN cargo build --release

# Stage 2: Build the Next.js Frontend
# Use the same current Bun image for building and running the frontend.
FROM oven/bun:latest AS js-builder
WORKDIR /app

# Not a glob: `bun install --frozen-lockfile` silently re-resolves everything when the
# lockfile is absent, so a missing bun.lock must fail the build instead of quietly
# producing an image with unpinned dependencies.
COPY package.json bun.lock ./
RUN bun install --frozen-lockfile

COPY . ./

RUN bun run build

# Stage 3: Final runtime image
FROM debian:trixie-slim AS runner
WORKDIR /app

RUN apt-get update && apt-get install -y ca-certificates libssl3t64 curl && rm -rf /var/lib/apt/lists/*

# Copy bun from its official image rather than curl-piping the installer at build time:
# no network fetch of an installer script, and it tracks the js-builder stage.
COPY --from=oven/bun:latest /usr/local/bin/bun /usr/local/bin/bun

ENV NODE_ENV=production
ENV NEXT_TELEMETRY_DISABLED=1

# Copy Next.js standalone build
COPY --from=js-builder /app/.next/standalone ./
COPY --from=js-builder /app/.next/static ./.next/static
COPY --from=js-builder /app/public ./public

# Copy Rust backend
COPY --from=rust-builder /app/target/release/server /app/server

EXPOSE 6765

ENV SERVER_HOST=0.0.0.0
ENV SERVER_PORT=6765
ENV PORT=6766
ENV FRONTEND_HOST=127.0.0.1
ENV SERVER_PROXY_URL=http://127.0.0.1:6766
ENV DATA_DIR=/data

COPY <<'EOF' /app/start.sh
#!/bin/sh
set -e

export HOSTNAME="${FRONTEND_HOST:-127.0.0.1}"
bun server.js &
NEXT_PID=$!
trap "kill $NEXT_PID 2>/dev/null; exit" TERM INT
# Give Next.js a moment to bind before the Rust server starts proxying to it.
sleep 1
./server
kill $NEXT_PID 2>/dev/null
EOF
RUN chmod +x /app/start.sh

VOLUME ["/data"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:6765/api/health || exit 1

CMD ["/app/start.sh"]
