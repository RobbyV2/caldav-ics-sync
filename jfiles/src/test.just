import "../common.just"

# Run all Rust workspace tests
test:
  cd {{ROOT}} && cargo test --workspace

# Run the server tests with the opt-in transports (h2c, HTTPS, HTTP/3)
test-features:
  cd {{ROOT}} && cargo test -p caldav-ics-sync-server --features http2,http3

# Run frontend unit tests
test-ui:
  cd {{ROOT}} && bun run test:ui

# Watch frontend unit tests
test-ui-watch:
  cd {{ROOT}} && bun test --watch app

# Run all backend and frontend tests
test-all: test test-ui
