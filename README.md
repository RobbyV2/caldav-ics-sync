# CalDAV/ICS Sync

<div align="center">
  <p>
    <img src="https://github.com/RobbyV2/caldav-ics-sync/actions/workflows/ci.yml/badge.svg" alt="CI">
    <img src="https://img.shields.io/github/v/release/RobbyV2/caldav-ics-sync?color=green&label=Version" alt="Version">
    <img src="https://img.shields.io/badge/License-MIT-green.svg" alt="License">
  </p>
</div>

A self-hosted bidirectional synchronization service between CalDAV servers and ICS files. Manage multiple sync configurations through a web UI or REST API.

Built with Rust (Axum) backend and Next.js frontend. All configuration and data stored in SQLite.

## Interface

![UI](assets/UI.png)

## Features

- **CalDAV to ICS (Sources)** -- Pull events from CalDAV servers and serve them as subscribable ICS endpoints
- **ICS to CalDAV (Destinations)** -- Push events from ICS files to CalDAV servers with configurable sync behavior
- **Multi-source/destination management** -- Add, edit, and delete configurations via the web UI or API
- **Custom ICS paths** -- Each source gets a user-defined URL path (e.g., `/ics/work-calendar`)
- **Automatic background sync** -- Per-source/destination configurable sync intervals
- **Sync options** -- Control whether to sync past events (`sync_all`) and whether to preserve local CalDAV events not in ICS (`keep_local`)
- **Trailing slash compatibility** -- Automatically retries CalDAV requests with toggled trailing slash for servers like Feishu/Nextcloud
- **Password security** -- Passwords are never returned in API responses; stored in plain text for CalDAV authentication. Sending an empty password on update preserves the existing value
- **OpenAPI spec** -- Full API documentation at `/api/openapi.json`, with Swagger UI at `/api/swagger-ui`
- **Health checks** -- `/api/health` (liveness), `/api/ready` (database readiness) and `/api/health/detailed` endpoints with live status in the UI
- **Public ICS URLs** - Optionally expose ICS feeds without authentication for Google Calendar and similar services
- **Windows Fluent UI** -- Dashboard styled with windows-ui-fabric for a native Windows look
- **Hardened server** -- Security headers, request IDs, structured (JSON) logs, request timeouts and body limits, a strict CORS policy, and a proxy that only forwards page `GET`/`HEAD` requests to Next.js
- **Typed API client** -- The UI's API types are generated from the committed OpenAPI contract, so a backend change that breaks the UI fails to type-check
- **Optional HTTPS and HTTP/3** -- Built-in TLS (post-quantum key exchange) and HTTP/3 behind Cargo features

## Quick Start (Docker)

```bash
docker run -d \
  --name cal-sync \
  -p 6765:6765 \
  -v $(pwd)/data:/data \
  ghcr.io/robbyv2/caldav-ics-sync:latest
```

Open `http://localhost:6765` to access the dashboard.

## Docker Compose

```yaml
services:
  cal-sync:
    image: ghcr.io/robbyv2/caldav-ics-sync:latest
    container_name: cal-sync
    ports:
      - '6765:6765'
    volumes:
      - ./data:/data
    # Optional: uncomment to enable HTTP Basic Auth on all routes.
    # Use AUTH_PASSWORD for plain text or AUTH_PASSWORD_HASH for argon2 (not both).
    # environment:
    #   - AUTH_USERNAME=admin
    #   - AUTH_PASSWORD=yourpassword
    #   # Or use a hashed password instead:
    #   # - AUTH_PASSWORD_HASH=$$argon2id$$v=19$$m=19456,t=2,p=1$$...
    restart: unless-stopped
```

> [!NOTE]
> `AUTH_USERNAME` plus exactly one of `AUTH_PASSWORD` or `AUTH_PASSWORD_HASH` enables auth. Setting both password vars is an error. Generate a hash with: `echo -n "yourpassword" | argon2 yoursalt -id -e`

> [!IMPORTANT]
> When setting `AUTH_PASSWORD_HASH` via docker compose environment variables, you _must_ escape each `$` with another `$` (or just pass in an env file)

## Configuration

All sync configuration (sources, destinations, credentials) is managed through the web UI. The environment variables below tune the server. Each one is also a command-line flag: run `./server --help` to list them with their defaults. Invalid values stop the server at startup with a message naming the setting.

| Variable             | Default                   | Description                                                                                   |
| -------------------- | ------------------------- | --------------------------------------------------------------------------------------------- |
| `APP_MODE`           | `full`                    | `full` serves the UI through the Rust server; `api-only` serves only `/api` and `/ics`        |
| `SERVER_HOST`        | `127.0.0.1`               | Bind address (the Docker image sets `0.0.0.0`)                                                |
| `SERVER_PORT`        | `6765`                    | Rust server port (user-facing)                                                                |
| `PORT`               | `6766`                    | Next.js internal port                                                                         |
| `FRONTEND_HOST`      | `127.0.0.1`               | Next.js bind address. Keep it on loopback so the UI is only reachable through the Rust server |
| `SERVER_PROXY_URL`   | `http://127.0.0.1:$PORT`  | Internal proxy target for UI pages                                                            |
| `DATA_DIR`           | `./data`                  | Directory for SQLite database                                                                 |
| `DB_PATH`            | `DATA_DIR/caldav-sync.db` | Full path to SQLite database file                                                             |
| `AUTH_USERNAME`      | _(unset)_                 | Basic Auth username (required to enable auth)                                                 |
| `AUTH_PASSWORD`      | _(unset)_                 | Plain text password (mutually exclusive with hash)                                            |
| `AUTH_PASSWORD_HASH` | _(unset)_                 | Argon2 PHC-format hash (mutually exclusive with above)                                        |

### Rate limiting

Disabled unless `RATE_LIMIT_PER_SECOND` is set. It covers `/api` and `/ics`; proxied frontend assets are never rate limited. It runs before Basic Auth, so requests with wrong credentials use up the client's budget too (password guessing is throttled). Throttled requests get `429 Too Many Requests` with a `Retry-After` header.

| Variable                | Default   | Description                                                              |
| ----------------------- | --------- | ------------------------------------------------------------------------ |
| `RATE_LIMIT_PER_SECOND` | _(unset)_ | Requests per second per client; unset disables it                        |
| `RATE_LIMIT_BURST`      | `60`      | Burst allowance above the sustained rate                                 |
| `TRUSTED_PROXIES`       | _(unset)_ | Comma-separated reverse-proxy IPs/CIDRs allowed to forward the client IP |

> [!IMPORTANT]
> Behind a reverse proxy, every request arrives with the proxy's address, so all clients share one bucket. Set `TRUSTED_PROXIES` to the proxy's addresses (e.g. `172.16.0.0/12` for a Docker network). Forwarded headers are only honoured when the connection comes from one of them, so clients cannot forge their way into another bucket. `X-Forwarded-For` is walked right to left past the trusted hops; `X-Real-IP`, then `CF-Connecting-IP`, are used only when it is absent.
>
> `TRUSTED_PROXIES` replaces `RATE_LIMIT_TRUST_PROXY`, which trusted those headers from anyone. The server refuses to start with `RATE_LIMIT_TRUST_PROXY=true` until `TRUSTED_PROXIES` is set.

### Security and limits

| Variable               | Default         | Description                                                                                         |
| ---------------------- | --------------- | --------------------------------------------------------------------------------------------------- |
| `CORS_ORIGINS`         | _(same origin)_ | Comma-separated origins allowed to call the API from a browser (with credentials), or `*` (without) |
| `REQUEST_TIMEOUT_SECS` | `300`           | Timeout for `/api` and `/ics` requests (manual syncs run inside the request)                        |
| `MAX_BODY_BYTES`       | `1048576`       | Maximum `/api` request body size                                                                    |

Every response carries `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`, `Permissions-Policy` and an `X-Request-Id` (an incoming one is kept). The UI proxy only forwards `GET`/`HEAD` page requests to Next.js and refuses protocol upgrades and React Server Action probes.

### HTTPS and HTTP/3

Built into the server behind Cargo features: `tls` for HTTPS (HTTP/1.1 + HTTP/2) and `http3` for HTTPS plus HTTP/3 over QUIC on the same port, advertised via `Alt-Svc`. Build the image with `--build-arg CARGO_FEATURES=http3` (or `cargo build -p caldav-ics-sync-server --features http3`), then set:

| Variable   | Default   | Description                                                      |
| ---------- | --------- | ---------------------------------------------------------------- |
| `TLS_CERT` | _(unset)_ | PEM certificate chain; with `TLS_KEY`, the listener serves HTTPS |
| `TLS_KEY`  | _(unset)_ | PEM private key                                                  |
| `HTTP3`    | `true`    | Also serve HTTP/3 (UDP, same port) when built with `http3`       |

### Logging

| Variable     | Default                                   | Description                                                       |
| ------------ | ----------------------------------------- | ----------------------------------------------------------------- |
| `RUST_LOG`   | `info`                                    | Log filter, e.g. `warn,caldav_ics_sync_api=debug,tower_http=info` |
| `LOG_FORMAT` | `json` (release builds), `pretty` (debug) | `json` or `pretty`                                                |

### API docs

| Variable     | Default | Description                                               |
| ------------ | ------- | --------------------------------------------------------- |
| `SWAGGER_UI` | `true`  | Set to `false` to serve only the raw spec, without the UI |

Swagger UI is served at `/api/swagger-ui` (its assets load from a pinned CDN release with Subresource Integrity), and the raw spec at `/api/openapi.json`. Both sit behind Basic Auth when it is enabled.

### Web UI

| Variable              | Default         | Description                                                                          |
| --------------------- | --------------- | ------------------------------------------------------------------------------------ |
| `NEXT_PUBLIC_API_URL` | _(same origin)_ | Point the UI at a backend on another origin (list the UI's origin in `CORS_ORIGINS`) |

## Concepts

### Sources (CalDAV to ICS)

A source pulls events from a CalDAV server and exposes them as an ICS file at a custom path. Configure:

- CalDAV URL, username, and password
- ICS path (the URL path where the ICS file is served, e.g., `/ics/my-calendar`)
- Sync interval (seconds/minutes/hours, 0 for manual only)

#### Public ICS URLs

Sources can optionally make their ICS feed publicly accessible (without HTTP Basic Auth). Enable via the "Make ICS URL public" checkbox when creating or editing a source.

- **With custom path**: A dedicated URL at `/ics/public/{custom-path}` serves the feed without auth. The standard `/ics/{path}` still requires credentials.
- **Without custom path** (field left empty): The standard `/ics/{path}` URL becomes accessible without auth.

This is useful for services like Google Calendar that cannot supply HTTP Basic Auth credentials when subscribing to ICS feeds.

### Destinations (ICS to CalDAV)

A destination downloads an ICS file from a URL and uploads each event to a CalDAV server. Inspired by [ics_caldav_sync](https://github.com/przemub/ics_caldav_sync). Configure:

- ICS source URL (the remote ICS file to download)
- CalDAV server URL, calendar name, username, and password
- Sync interval (seconds/minutes/hours)
- `sync_all` -- whether to sync past events or only future ones
- `keep_local` -- whether to preserve CalDAV events that don't exist in the ICS file

## API

The full OpenAPI spec is available at `/api/openapi.json`.

### Sources

| Method   | Path                      | Description                              |
| -------- | ------------------------- | ---------------------------------------- |
| `GET`    | `/api/sources`            | List all sources                         |
| `POST`   | `/api/sources`            | Create a source                          |
| `PUT`    | `/api/sources/:id`        | Update a source                          |
| `DELETE` | `/api/sources/:id`        | Delete a source                          |
| `POST`   | `/api/sources/:id/sync`   | Trigger sync                             |
| `GET`    | `/api/sources/:id/status` | Source status                            |
| `GET`    | `/ics/:path`              | Serve ICS file                           |
| `GET`    | `/ics/public/:path`       | Serve public ICS feed (no auth required) |

### Source Paths

Additional ICS/public paths per source, managed via API (not shown in the UI).

| Method   | Path                              | Description             |
| -------- | --------------------------------- | ----------------------- |
| `GET`    | `/api/sources/:id/paths`          | List paths for a source |
| `POST`   | `/api/sources/:id/paths`          | Add a path to a source  |
| `PUT`    | `/api/sources/:id/paths/:path_id` | Update a source path    |
| `DELETE` | `/api/sources/:id/paths/:path_id` | Delete a source path    |

Each source path has a `path` (served at `/ics/{path}`) and an `is_public` flag. When `is_public` is true, the path is also accessible without authentication at `/ics/public/{path}`, and the standard `/ics/{path}` URL is auth-exempt. Paths are validated for uniqueness across all sources and source paths.

### Destinations

| Method   | Path                         | Description           |
| -------- | ---------------------------- | --------------------- |
| `GET`    | `/api/destinations`          | List all destinations |
| `POST`   | `/api/destinations`          | Create a destination  |
| `PUT`    | `/api/destinations/:id`      | Update a destination  |
| `DELETE` | `/api/destinations/:id`      | Delete a destination  |
| `POST`   | `/api/destinations/:id/sync` | Trigger reverse sync  |

### Health

| Method | Path                   | Description                                            |
| ------ | ---------------------- | ------------------------------------------------------ |
| `GET`  | `/api/health`          | Liveness check (no auth)                               |
| `GET`  | `/api/ready`           | Readiness: `503` unless the database answers (no auth) |
| `GET`  | `/api/health/detailed` | Detailed health                                        |

## Local Development

All commands use [just](https://github.com/casey/just) via the `jfiles/` directory.

```bash
just src setup        # Install dependencies, create .env.local, install hooks, generate types
just src dev          # Run both servers (Rust + Next.js) with hot reload
just src ci           # Every check CI runs (fmt, both clippy passes, tests, lint, types, drift)
just src gen-api      # Regenerate the OpenAPI contract and the UI's TypeScript types
just src fmt          # Format and lint all code
just src build-all    # Full production build
just src build-single # One self-contained binary with the UI embedded (target/dist/server)
just src prod         # Build and run production
just src docker       # Build the Docker image
```

Navigate to `http://127.0.0.1:6765`.

### Project layout

| Path            | Contents                                                                                      |
| --------------- | --------------------------------------------------------------------------------------------- |
| `crates/api`    | HTTP handlers, the SQLite store, the CalDAV/ICS sync engine, and the OpenAPI contract         |
| `crates/server` | The `server` binary: configuration, auth, rate limiting, ICS serving, the UI proxy, TLS/HTTP3 |
| `app`           | The Next.js dashboard; `app/lib/api.gen.d.ts` is generated from `crates/api/openapi.json`     |

The OpenAPI contract (`crates/api/openapi.json`) and the UI's types are committed. A Rust test fails when the contract no longer matches the handlers, and CI fails when the types no longer match the contract; `just src gen-api` refreshes both.

Cargo profiles: `release` (thin LTO) for local and CI builds, `dist` (fat LTO, one codegen unit) for the Docker image and `just src build-dist` / `build-pgo`.

## Data Storage

All configuration and synced ICS data is stored in a single SQLite database. By default this is at `DATA_DIR/caldav-sync.db`, but can be overridden with the `DB_PATH` environment variable. Mount `/data` as a Docker volume for persistence.

The container runs the server as an unprivileged `appuser`. It starts as root only to hand `/data` to that user, so volumes written by earlier images (which ran as root) keep working.

## Template baseline and updates

The shared infrastructure is reconciled through
[`rust-next` commit `af89fe4`](https://github.com/RobbyV2/rust-next/commit/af89fe4)
(2026-12-14). The July import was a copy, so there is no shared Git merge base; each
update is ported by hand. This one brings the template's crate split (`crates/api`,
`crates/server`), the validated CLI/env configuration, the CORS policy, trusted-proxy
client IPs and the GCRA rate limiter, security headers, request IDs and structured
logs, the committed OpenAPI contract with generated TypeScript types, Swagger UI from
a pinned CDN release, the opt-in HTTPS/HTTP/3 and embedded-frontend builds, Cargo
build profiles, and the Docker, CI, pre-commit and `just` tooling. It preserves this
app's CalDAV routes, authentication, SQLite data, UI, ports, environment variable
names and release workflow. The template's WASM example, protobuf/ConnectRPC demo and
static GitHub Pages demo are not part of this server-backed application.

Next.js binds to `127.0.0.1` by default in development, production, and Docker.
Set `FRONTEND_HOST` only when deliberately running the frontend on another
interface. Expose the Rust port (`6765`), which enforces authentication and the
frontend request guard. Frontend proxy requests accept GET/HEAD, plus the exact
Next.js development endpoints in debug builds; API writes continue through `/api`.

Run the checks after updating dependencies (`just src ci` runs all of them):

```bash
bun install --frozen-lockfile
bun run format:check
bun run lint
bun run typecheck
bun run test:ui
bun run build
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets -- -D warnings -C debug-assertions=off
cargo test --workspace
cargo test -p caldav-ics-sync-server --features http2,http3
```

## Diagnosing sync failures

Upstream requests identify the application with a versioned User-Agent; some
calendar providers reject anonymous clients with an HTML error page.
Sync errors retain their underlying HTTP status or transport cause. A failed
CalDAV REPORT aborts the source sync instead of replacing the cached feed with
partial results. ICS downloads reject HTTP errors and non-calendar responses
(including login pages). Upstream requests have a 15-second connection timeout
and a 120-second request timeout. Relative calendar hrefs are resolved against
the CalDAV URL, including its port and path.

An HTTP `401` from this application's `/api/sources` is its own Basic Auth
challenge, before any CalDAV connection is attempted. Check the running
container's `AUTH_USERNAME` and either `AUTH_PASSWORD` or `AUTH_PASSWORD_HASH`;
the CalDAV account credentials are separate. Special characters are supported.
When supplying credentials through a shell, dotenv file, or Compose file, follow
that format's quoting and interpolation rules. Keep local diagnostic credentials
in ignored files; `i.txt`, environment files, and local data are excluded from
the Docker build context.
