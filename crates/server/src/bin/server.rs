use std::net::SocketAddr;

use caldav_ics_sync_api::{AppState, auto_sync};
use caldav_ics_sync_server::auth::AuthConfig;
use caldav_ics_sync_server::build_router;
use caldav_ics_sync_server::config::{AppConfig, Cli, LogFormat, RuntimeMode};
use clap::Parser;
use tracing::info;
use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt};

fn init_tracing(config: &AppConfig) {
    let registry = tracing_subscriber::registry().with(config.log_filter.clone());
    match config.log_format {
        LogFormat::Json => registry.with(fmt::layer().json()).init(),
        LogFormat::Pretty => registry.with(fmt::layer()).init(),
    }
}

fn open_database(path: &str) -> anyhow::Result<rusqlite::Connection> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = rusqlite::Connection::open(path)?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    caldav_ics_sync_api::db::init_db(&conn)?;
    Ok(conn)
}

fn log_startup(config: &AppConfig) {
    match &config.mode {
        #[cfg(feature = "embed-frontend")]
        RuntimeMode::Full { .. } => {
            info!("Starting caldav-ics-sync server [mode: single-binary embedded frontend]");
        }
        #[cfg(not(feature = "embed-frontend"))]
        RuntimeMode::Full { proxy_target } => {
            info!("Starting caldav-ics-sync server [mode: full]");
            info!("Proxying frontend requests to {}", proxy_target.as_str());
        }
        RuntimeMode::ApiOnly => {
            info!("Starting caldav-ics-sync server [mode: api-only]");
        }
    }

    match &config.auth {
        AuthConfig::Disabled => {
            info!("HTTP Basic Auth disabled (AUTH_USERNAME not set or no password configured)");
        }
        AuthConfig::PlainText { username, .. } => {
            info!("HTTP Basic Auth enabled for user '{username}' (plain text)");
        }
        AuthConfig::Hashed { username, .. } => {
            info!("HTTP Basic Auth enabled for user '{username}' (argon2 hash)");
        }
    }

    match config.rate_limit {
        Some(limit) => info!(
            "Rate limiting /api and /ics: {} req/s, burst {} (forwarded client IPs trusted from: {})",
            limit.per_second,
            limit.burst,
            if config.trusted_proxies.is_empty() {
                "nobody"
            } else {
                "TRUSTED_PROXIES"
            }
        ),
        None => info!("Rate limiting disabled (RATE_LIMIT_PER_SECOND not set)"),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::from_filename(".env.local");
    let _ = dotenvy::dotenv();

    let config = Cli::parse().into_config()?;
    init_tracing(&config);

    let conn = open_database(&config.db_path)?;
    info!("Database initialized at {}", config.db_path);

    let state = AppState::new(conn);
    auto_sync::register_all(&state.sync_tasks, &state);

    let app = build_router(&config, state)?;

    let addr = config.addr();
    let listener = tokio::net::TcpListener::bind(&addr).await?;

    log_startup(&config);

    #[cfg(feature = "tls")]
    if let Some(tls) = &config.tls {
        return serve_tls(&config, tls, listener, app).await;
    }

    info!("Listening on http://{addr}");
    // `into_make_service_with_connect_info` supplies the peer address that the rate
    // limiter keys on.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    info!("Server shutdown complete");
    Ok(())
}

/// HTTPS (HTTP/1.1 + HTTP/2), plus HTTP/3 on the same port when enabled, sharing one shutdown.
#[cfg(feature = "tls")]
async fn serve_tls(
    config: &AppConfig,
    tls: &caldav_ics_sync_server::config::TlsConfig,
    listener: tokio::net::TcpListener,
    app: axum::Router,
) -> anyhow::Result<()> {
    use tokio::sync::watch;

    let cert = caldav_ics_sync_server::tls::Certificate::load(&tls.cert, &tls.key)?;
    let local = listener.local_addr()?;
    let (stop, stopped) = watch::channel(false);
    let wait = |mut rx: watch::Receiver<bool>| async move {
        let _ = rx.wait_for(|stopped| *stopped).await;
    };
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = stop.send(true);
    });

    #[cfg(feature = "http3")]
    let (app, h3) = if tls.http3 {
        use axum::http::{HeaderValue, header};
        use tower_http::set_header::SetResponseHeaderLayer;

        let h3 = tokio::spawn(caldav_ics_sync_server::http3::serve(
            local,
            app.clone(),
            cert.server_config(&[b"h3"])?,
            caldav_ics_sync_server::http3::Limits {
                max_body_bytes: config.max_body_bytes.get(),
                body_timeout: config.request_timeout,
            },
            wait(stopped.clone()),
        ));
        info!("Serving HTTP/3 on udp://{local}");
        let alt_svc = HeaderValue::from_str(&caldav_ics_sync_server::http3::alt_svc(local.port()))?;
        let app = app.layer(SetResponseHeaderLayer::if_not_present(
            header::ALT_SVC,
            alt_svc,
        ));
        (app, Some(h3))
    } else {
        (app, None)
    };
    #[cfg(not(feature = "http3"))]
    let _ = config;

    info!("Listening on https://{local}");
    caldav_ics_sync_server::tls::serve(
        listener,
        app,
        cert.server_config(&[b"h2", b"http/1.1"])?,
        wait(stopped),
    )
    .await?;

    #[cfg(feature = "http3")]
    if let Some(h3) = h3 {
        h3.await??;
    }
    info!("Server shutdown complete");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("Received Ctrl+C, shutting down..."),
        _ = terminate => info!("Received SIGTERM, shutting down..."),
    }
}
