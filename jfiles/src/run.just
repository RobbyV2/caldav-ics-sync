import "../common.just"

# Ports: the Rust server listens on SERVER_PORT (6765) and proxies the UI to Next.js on PORT (6766).

# === FULL MODE (default) ===

# Run full-stack development (Rust proxy + Next.js dev server + OpenAPI types)
dev: gen
  #!/usr/bin/env bash
  set -euo pipefail
  cd "{{ROOT}}"
  trap 'kill 0' SIGINT
  {{DOTENVX}} bash -c 'FRONTEND_HOST=${FRONTEND_HOST:-127.0.0.1} exec bun run dev' 2>&1 | sed 's/^/[WEB] /' &
  sleep 2
  {{DOTENVX}} cargo run --bin server 2>&1 | sed 's/^/[RUST] /' &
  wait

# Run production (assumes already built)
start-prod:
  #!/usr/bin/env bash
  set -euo pipefail
  cd "{{ROOT}}"
  trap 'kill 0' SIGINT
  {{DOTENVX}} bash -c 'HOSTNAME=${FRONTEND_HOST:-127.0.0.1} PORT=${PORT:-6766} exec bun ./.next/standalone/server.js' 2>&1 | sed 's/^/[WEB] /' &
  sleep 2
  {{DOTENVX}} ./target/release/server 2>&1 | sed 's/^/[RUST] /' &
  wait

# Build and run full-stack production
prod: build-all start-prod

# === API-ONLY MODE ===

# Run API-only development (Rust API server only)
api:
  cd {{ROOT}} && APP_MODE=api-only {{DOTENVX}} cargo run --bin server

# Run API server in release mode
api-release:
  cd {{ROOT}} && APP_MODE=api-only {{DOTENVX}} cargo run --bin server --release

# Print the generated OpenAPI JSON spec
openapi:
  cd {{ROOT}} && cargo run --quiet -p caldav-ics-sync-api --bin export_openapi

# === FRONTEND-ONLY ===

# Run Next.js dev server only (rewrites /api and /ics to a Rust server started with `just src api`)
frontend:
  cd {{ROOT}} && APP_MODE=api-only {{DOTENVX}} bun run dev

# Run Next.js production server
frontend-prod:
  cd {{ROOT}} && {{DOTENVX}} bun run start

# === HTTPS / HTTP/3 ===

# Create a localhost TLS certificate in .certs/ (mkcert when installed: browser-trusted)
dev-cert:
  #!/usr/bin/env bash
  set -euo pipefail
  cd "{{ROOT}}"
  mkdir -p .certs
  if command -v mkcert >/dev/null 2>&1; then
    mkcert -cert-file .certs/localhost.pem -key-file .certs/localhost-key.pem localhost 127.0.0.1 ::1
  else
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 365 \
      -subj '/CN=localhost' -addext 'subjectAltName=DNS:localhost,IP:127.0.0.1,IP:::1' \
      -keyout .certs/localhost-key.pem -out .certs/localhost.pem 2>/dev/null
    echo "Self-signed (install mkcert for a browser-trusted certificate)"
  fi
  echo "TLS_CERT=.certs/localhost.pem TLS_KEY=.certs/localhost-key.pem"

# Run the API server over HTTPS + HTTP/3 with the dev certificate
api-h3: dev-cert
  cd {{ROOT}} && APP_MODE=api-only TLS_CERT=.certs/localhost.pem TLS_KEY=.certs/localhost-key.pem \
    {{DOTENVX}} cargo run -p caldav-ics-sync-server --features http3 --bin server
