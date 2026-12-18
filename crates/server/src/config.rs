use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use axum::http::HeaderValue;
use tracing_subscriber::filter::{LevelFilter, Targets};

use crate::auth::AuthConfig;
use crate::client_ip::TrustedProxies;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum AppMode {
    /// Serve `/api/*` and `/ics/*`, and proxy every other GET/HEAD to Next.js.
    Full,
    /// Serve `/api/*` and `/ics/*` only (Next.js runs separately and rewrites them here).
    ApiOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum LogFormat {
    Pretty,
    Json,
}

impl Default for LogFormat {
    fn default() -> Self {
        if cfg!(debug_assertions) {
            Self::Pretty
        } else {
            Self::Json
        }
    }
}

/// A validated HTTP proxy target (scheme + authority + pre-built `Host` header).
/// Constructing this type guarantees the upstream URL is well-formed.
#[derive(Debug, Clone)]
pub struct ProxyTarget {
    scheme: hyper::http::uri::Scheme,
    authority: hyper::http::uri::Authority,
    host_header: HeaderValue,
    display: String,
}

impl ProxyTarget {
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        let uri: hyper::Uri = raw
            .parse()
            .with_context(|| format!("invalid SERVER_PROXY_URL '{raw}'"))?;
        let scheme = uri
            .scheme()
            .cloned()
            .unwrap_or(hyper::http::uri::Scheme::HTTP);
        ensure!(
            scheme == hyper::http::uri::Scheme::HTTP || scheme == hyper::http::uri::Scheme::HTTPS,
            "SERVER_PROXY_URL '{raw}' must use http or https scheme"
        );
        let authority = uri
            .authority()
            .cloned()
            .with_context(|| format!("SERVER_PROXY_URL '{raw}' must include host"))?;
        let host_header = HeaderValue::from_str(authority.as_str())
            .with_context(|| format!("invalid host header in SERVER_PROXY_URL '{raw}'"))?;
        let display = format!("{scheme}://{authority}");
        Ok(Self {
            scheme,
            authority,
            host_header,
            display,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.display
    }

    pub fn host_header(&self) -> HeaderValue {
        self.host_header.clone()
    }

    pub fn build_uri(&self, path_query: &str) -> Result<hyper::Uri, axum::http::StatusCode> {
        // Only accept origin-form paths (`/foo?bar`), never scheme-relative (`//evil`)
        // or authority-form (`@evil`), making URI authority confusion impossible.
        if !path_query.starts_with('/') || path_query.starts_with("//") {
            return Err(axum::http::StatusCode::BAD_REQUEST);
        }

        hyper::Uri::builder()
            .scheme(self.scheme.clone())
            .authority(self.authority.clone())
            .path_and_query(path_query)
            .build()
            .map_err(|_| axum::http::StatusCode::BAD_REQUEST)
    }
}

/// Resolved runtime mode. `Full` always carries a validated `ProxyTarget`;
/// `ApiOnly` carries none, making mismatched mode/proxy state unrepresentable.
#[derive(Debug, Clone)]
pub enum RuntimeMode {
    Full { proxy_target: ProxyTarget },
    ApiOnly,
}

/// CORS policy enforced by construction:
/// it is structurally impossible to combine wildcard/mirrored origins with credentials.
#[derive(Debug, Clone)]
pub enum CorsPolicy {
    /// No `CorsLayer` attached — same-origin requests work natively.
    Disabled,
    /// `CORS_ORIGINS=*` — any origin allowed, credentials strictly disabled.
    PermissiveNoCredentials,
    /// Explicit origin allowlist with credentials enabled.
    AllowList(Vec<HeaderValue>),
    /// Debug-only convenience: any `http://localhost:<port>` or `http://127.0.0.1:<port>`.
    #[cfg(debug_assertions)]
    LocalDev,
}

impl Default for CorsPolicy {
    /// Unset `CORS_ORIGINS`: any localhost origin in debug builds, same-origin only in release.
    fn default() -> Self {
        #[cfg(debug_assertions)]
        return Self::LocalDev;
        #[cfg(not(debug_assertions))]
        return Self::Disabled;
    }
}

impl CorsPolicy {
    /// Parses `CORS_ORIGINS`: `*` (any origin, no credentials) or a comma-separated allowlist.
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(Self::default());
        }
        if raw == "*" {
            return Ok(Self::PermissiveNoCredentials);
        }

        let origins: Vec<HeaderValue> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|origin| {
                ensure!(
                    origin != "*",
                    "CORS_ORIGINS cannot mix '*' with explicit origins"
                );
                HeaderValue::from_str(origin)
                    .with_context(|| format!("invalid CORS_ORIGINS entry: '{origin}'"))
            })
            .collect::<anyhow::Result<_>>()?;

        if origins.is_empty() {
            return Ok(Self::Disabled);
        }

        Ok(Self::AllowList(origins))
    }
}

/// Request rate limiting for the `/api` and `/ics` routes.
///
/// Opt-in: only active when `RATE_LIMIT_PER_SECOND` is set. Clients are keyed by peer IP, or
/// by their forwarded IP when the peer is one of `TRUSTED_PROXIES`.
#[derive(Debug, Clone, Copy)]
pub struct RateLimit {
    pub per_second: NonZeroU64,
    pub burst: NonZeroU32,
}

/// `RUST_LOG`-style target filter (`info`, `warn,caldav_ics_sync_server=debug,tower_http=trace`).
/// Uses `tracing_subscriber::filter::Targets`, which needs no regex engine.
fn parse_log_filter(raw: &str) -> Result<Targets, tracing_subscriber::filter::ParseError> {
    if raw.trim().is_empty() {
        return Ok(Targets::new().with_default(LevelFilter::INFO));
    }
    raw.parse()
}

/// Every setting is both a CLI flag and an environment variable (`.env.local` and `.env` are
/// loaded first); `server --help` lists them with their defaults. Values are parsed into
/// validated types here, so an invalid setting fails at startup with a precise message.
#[derive(Debug, clap::Parser)]
#[command(
    name = "server",
    version,
    about = "CalDAV/ICS sync server and Next.js proxy"
)]
pub struct Cli {
    /// Runtime mode
    #[arg(short, long, env = "APP_MODE", value_enum, default_value_t = AppMode::Full)]
    pub mode: AppMode,

    /// Bind address of the public entry point (0.0.0.0 to accept remote connections)
    #[arg(short = 'H', long, env = "SERVER_HOST", default_value = "127.0.0.1")]
    pub host: String,

    /// Bind port of the public entry point
    #[arg(short, long, env = "SERVER_PORT", default_value_t = 6765)]
    pub port: u16,

    /// Next.js port; the default proxy target in full mode is http://127.0.0.1:<PORT>
    #[arg(long, env = "PORT", default_value_t = 6766)]
    pub frontend_port: u16,

    /// Frontend URL that page requests are proxied to in full mode
    #[arg(long, env = "SERVER_PROXY_URL", value_parser = ProxyTarget::parse)]
    pub proxy_url: Option<ProxyTarget>,

    /// Directory holding the SQLite database
    #[arg(long, env = "DATA_DIR", default_value = "./data")]
    pub data_dir: String,

    /// Full path to the SQLite database [default: <DATA_DIR>/caldav-sync.db]
    #[arg(long, env = "DB_PATH")]
    pub db_path: Option<String>,

    /// HTTP Basic Auth username; enables auth together with a password option
    #[arg(long, env = "AUTH_USERNAME")]
    pub auth_username: Option<String>,

    /// HTTP Basic Auth password in plain text
    #[arg(
        long,
        env = "AUTH_PASSWORD",
        hide_env_values = true,
        conflicts_with = "auth_password_hash"
    )]
    pub auth_password: Option<String>,

    /// HTTP Basic Auth password as an Argon2 PHC-format hash
    #[arg(long, env = "AUTH_PASSWORD_HASH", hide_env_values = true)]
    pub auth_password_hash: Option<String>,

    /// `*` (any origin, no credentials) or a comma-separated origin allowlist.
    /// Unset: any localhost origin in debug builds, same-origin only in release builds
    #[arg(long, env = "CORS_ORIGINS", value_parser = CorsPolicy::parse)]
    pub cors_origins: Option<CorsPolicy>,

    /// Comma-separated reverse-proxy IPs/CIDRs allowed to set forwarded client-IP headers
    #[arg(long, env = "TRUSTED_PROXIES", value_parser = TrustedProxies::parse)]
    pub trusted_proxies: Option<TrustedProxies>,

    /// Replaced by TRUSTED_PROXIES; only read to fail loudly instead of silently ignoring it
    #[arg(
        long,
        env = "RATE_LIMIT_TRUST_PROXY",
        hide = true,
        default_value_t = false,
        action = clap::ArgAction::Set,
        value_parser = clap::builder::BoolishValueParser::new(),
    )]
    pub rate_limit_trust_proxy: bool,

    /// Log format [default: pretty in debug builds, json in release builds]
    #[arg(long, env = "LOG_FORMAT", value_enum)]
    pub log_format: Option<LogFormat>,

    /// Log filter, e.g. `info` or `warn,caldav_ics_sync_api=debug,tower_http=trace`
    #[arg(long = "log", env = "RUST_LOG", default_value = "info", value_parser = parse_log_filter)]
    pub log_filter: Targets,

    /// Serve Swagger UI at /api/swagger-ui
    #[arg(
        long,
        env = "SWAGGER_UI",
        default_value_t = true,
        action = clap::ArgAction::Set,
        value_parser = clap::builder::BoolishValueParser::new(),
    )]
    pub swagger_ui: bool,

    /// /api and /ics requests per second per client IP; unset disables rate limiting
    #[arg(long, env = "RATE_LIMIT_PER_SECOND")]
    pub rate_limit_per_second: Option<NonZeroU64>,

    /// /api and /ics burst size per client IP
    #[arg(long, env = "RATE_LIMIT_BURST", default_value = "60")]
    pub rate_limit_burst: NonZeroU32,

    /// /api and /ics request timeout in seconds (manual syncs run inside the request)
    #[arg(long, env = "REQUEST_TIMEOUT_SECS", default_value = "300")]
    pub request_timeout_secs: NonZeroU64,

    /// /api maximum request body size in bytes
    #[arg(long, env = "MAX_BODY_BYTES", default_value = "1048576")]
    pub max_body_bytes: NonZeroUsize,

    /// PEM certificate chain. With --tls-key, the listener serves HTTPS (HTTP/1.1 + HTTP/2)
    #[cfg(feature = "tls")]
    #[arg(long, env = "TLS_CERT", requires = "tls_key")]
    pub tls_cert: Option<std::path::PathBuf>,

    /// PEM private key for --tls-cert
    #[cfg(feature = "tls")]
    #[arg(long, env = "TLS_KEY", requires = "tls_cert")]
    pub tls_key: Option<std::path::PathBuf>,

    /// Also serve HTTP/3 over QUIC on the same port (UDP) when TLS is configured
    #[cfg(feature = "http3")]
    #[arg(
        long,
        env = "HTTP3",
        default_value_t = true,
        action = clap::ArgAction::Set,
        value_parser = clap::builder::BoolishValueParser::new(),
    )]
    pub http3: bool,
}

/// TLS settings for the opt-in `tls` / `http3` features.
#[cfg(feature = "tls")]
#[derive(Debug, Clone)]
pub struct TlsConfig {
    pub cert: std::path::PathBuf,
    pub key: std::path::PathBuf,
    /// Serve HTTP/3 alongside HTTPS (always `false` without the `http3` feature).
    pub http3: bool,
}

/// Fully resolved, validated runtime configuration.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub mode: RuntimeMode,
    pub host: String,
    pub server_port: u16,
    pub db_path: String,
    pub auth: AuthConfig,
    pub cors: CorsPolicy,
    pub trusted_proxies: TrustedProxies,
    pub log_format: LogFormat,
    pub log_filter: Targets,
    pub swagger_ui: bool,
    /// `None` when `RATE_LIMIT_PER_SECOND` is unset.
    pub rate_limit: Option<RateLimit>,
    pub request_timeout: Duration,
    pub max_body_bytes: NonZeroUsize,
    /// `Some` when TLS_CERT and TLS_KEY are set: serve HTTPS (and HTTP/3) instead of plain HTTP.
    #[cfg(feature = "tls")]
    pub tls: Option<TlsConfig>,
}

impl Cli {
    pub fn into_config(self) -> anyhow::Result<AppConfig> {
        let trusted_proxies = self.trusted_proxies.unwrap_or_default();
        if self.rate_limit_trust_proxy && trusted_proxies == TrustedProxies::None {
            bail!(
                "RATE_LIMIT_TRUST_PROXY was replaced by TRUSTED_PROXIES: set TRUSTED_PROXIES to \
                 your reverse proxy's IPs/CIDRs (e.g. 172.16.0.0/12) and remove \
                 RATE_LIMIT_TRUST_PROXY"
            );
        }

        let mode = match self.mode {
            AppMode::Full => RuntimeMode::Full {
                proxy_target: match self.proxy_url {
                    Some(target) => target,
                    None => {
                        ProxyTarget::parse(&format!("http://127.0.0.1:{}", self.frontend_port))?
                    }
                },
            },
            AppMode::ApiOnly => RuntimeMode::ApiOnly,
        };

        let db_path = self
            .db_path
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| format!("{}/caldav-sync.db", self.data_dir));

        Ok(AppConfig {
            mode,
            host: self.host,
            server_port: self.port,
            db_path,
            auth: AuthConfig::new(
                self.auth_username.as_deref(),
                self.auth_password.as_deref(),
                self.auth_password_hash.as_deref(),
            ),
            cors: self.cors_origins.unwrap_or_default(),
            trusted_proxies,
            log_format: self.log_format.unwrap_or_default(),
            log_filter: self.log_filter,
            swagger_ui: self.swagger_ui,
            rate_limit: self.rate_limit_per_second.map(|per_second| RateLimit {
                per_second,
                burst: self.rate_limit_burst,
            }),
            request_timeout: Duration::from_secs(self.request_timeout_secs.get()),
            max_body_bytes: self.max_body_bytes,
            #[cfg(feature = "tls")]
            tls: self
                .tls_cert
                .zip(self.tls_key)
                .map(|(cert, key)| TlsConfig {
                    cert,
                    key,
                    #[cfg(feature = "http3")]
                    http3: self.http3,
                    #[cfg(not(feature = "http3"))]
                    http3: false,
                }),
        })
    }
}

impl AppConfig {
    pub fn addr(&self) -> String {
        format!("{}:{}", self.host, self.server_port)
    }

    /// Defaults for tests: API-only, no auth, no rate limit, same-origin CORS.
    #[doc(hidden)]
    pub fn for_tests() -> Self {
        Self {
            mode: RuntimeMode::ApiOnly,
            host: "127.0.0.1".into(),
            server_port: 0,
            db_path: ":memory:".into(),
            auth: AuthConfig::Disabled,
            cors: CorsPolicy::Disabled,
            trusted_proxies: TrustedProxies::None,
            log_format: LogFormat::Pretty,
            log_filter: Targets::new(),
            swagger_ui: true,
            rate_limit: None,
            request_timeout: Duration::from_secs(30),
            max_body_bytes: NonZeroUsize::new(1024 * 1024).expect("nonzero"),
            #[cfg(feature = "tls")]
            tls: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn cors_policy_enforces_sound_variants() {
        assert!(matches!(
            CorsPolicy::parse("*").expect("wildcard"),
            CorsPolicy::PermissiveNoCredentials
        ));
        assert!(CorsPolicy::parse("*,https://example.com").is_err());
        match CorsPolicy::parse("https://a.com, https://b.com").expect("list") {
            CorsPolicy::AllowList(origins) => assert_eq!(origins.len(), 2),
            other => panic!("expected AllowList, got {other:?}"),
        }
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn cli_parses_into_validated_config() {
        let config = Cli::try_parse_from([
            "server",
            "--mode",
            "api-only",
            "--cors-origins",
            "*",
            "--trusted-proxies",
            "10.0.0.0/8",
            "--log",
            "warn,caldav_ics_sync_server=debug",
            "--swagger-ui",
            "no",
            "--rate-limit-per-second",
            "5",
            "--data-dir",
            "/srv/caldav",
            "--auth-username",
            "admin",
            "--auth-password",
            "secret",
        ])
        .expect("valid flags")
        .into_config()
        .expect("valid config");
        assert!(matches!(config.mode, RuntimeMode::ApiOnly));
        assert!(matches!(config.cors, CorsPolicy::PermissiveNoCredentials));
        assert!(matches!(
            config.trusted_proxies,
            TrustedProxies::AllowList(_)
        ));
        assert!(!config.swagger_ui);
        let limit = config.rate_limit.expect("rate limit enabled");
        assert_eq!(limit.per_second.get(), 5);
        assert_eq!(limit.burst.get(), 60);
        assert_eq!(config.db_path, "/srv/caldav/caldav-sync.db");
        assert!(matches!(config.auth, AuthConfig::PlainText { .. }));

        for bad in [
            &["server", "--rate-limit-per-second", "0"][..],
            &["server", "--cors-origins", "*,https://a.com"],
            &["server", "--proxy-url", "ftp://x"],
            &["server", "--log", "not a filter=="],
            &[
                "server",
                "--auth-password",
                "a",
                "--auth-password-hash",
                "$argon2id$v=19$m=19456,t=2,p=1$x$y",
            ],
        ] {
            assert!(
                Cli::try_parse_from(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn defaults_keep_rate_limiting_off_and_derive_the_db_path() {
        let config = Cli::try_parse_from(["server"])
            .expect("valid flags")
            .into_config()
            .expect("valid config");
        assert!(config.rate_limit.is_none());
        assert_eq!(config.db_path, "./data/caldav-sync.db");
        assert!(matches!(config.auth, AuthConfig::Disabled));
        match config.mode {
            RuntimeMode::Full { proxy_target } => {
                assert_eq!(proxy_target.as_str(), "http://127.0.0.1:6766")
            }
            RuntimeMode::ApiOnly => panic!("full mode is the default"),
        }

        let explicit = Cli::try_parse_from(["server", "--db-path", "/tmp/x.db"])
            .expect("valid flags")
            .into_config()
            .expect("valid config");
        assert_eq!(explicit.db_path, "/tmp/x.db");
    }

    #[test]
    fn legacy_trust_proxy_flag_requires_trusted_proxies() {
        let legacy = Cli::try_parse_from(["server", "--rate-limit-trust-proxy", "true"])
            .expect("valid flags")
            .into_config();
        assert!(legacy.is_err(), "must point at TRUSTED_PROXIES");

        let migrated = Cli::try_parse_from([
            "server",
            "--rate-limit-trust-proxy",
            "true",
            "--trusted-proxies",
            "172.16.0.0/12",
        ])
        .expect("valid flags")
        .into_config();
        assert!(migrated.is_ok());
    }

    #[test]
    fn proxy_target_rejects_invalid_schemes_and_authority_confusion() {
        assert!(ProxyTarget::parse("ftp://127.0.0.1:6766").is_err());
        assert!(ProxyTarget::parse("/relative").is_err());

        let target = ProxyTarget::parse("http://127.0.0.1:6766").expect("valid target");
        assert_eq!(
            target
                .build_uri("/_next/static/a.js?v=1")
                .expect("valid")
                .to_string(),
            "http://127.0.0.1:6766/_next/static/a.js?v=1"
        );
        for bad in ["//evil.com/", "@evil.com/", "http://evil.com/"] {
            assert_eq!(
                target.build_uri(bad),
                Err(axum::http::StatusCode::BAD_REQUEST)
            );
        }
    }
}
