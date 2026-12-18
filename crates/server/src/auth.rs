use std::sync::Arc;

use argon2::{
    Argon2,
    password_hash::{PasswordVerifier, phc::PasswordHash},
};
use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::Engine;
use caldav_ics_sync_api::AppState;
use subtle::ConstantTimeEq;

/// Probes stay reachable without credentials (container health checks, load balancers).
const AUTH_EXEMPT_PATHS: &[&str] = &["/api/health", "/api/ready"];

#[derive(Clone)]
pub enum AuthConfig {
    Disabled,
    PlainText {
        username: String,
        password: String,
    },
    Hashed {
        username: String,
        password_hash: String,
    },
}

/// Never prints credentials (the config is logged at debug level and shows up in panics).
impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => f.write_str("Disabled"),
            Self::PlainText { username, .. } => f
                .debug_struct("PlainText")
                .field("username", username)
                .finish_non_exhaustive(),
            Self::Hashed { username, .. } => f
                .debug_struct("Hashed")
                .field("username", username)
                .finish_non_exhaustive(),
        }
    }
}

impl AuthConfig {
    /// Auth is enabled when a username and one password option are set (empty values count
    /// as unset). The hash wins if both are somehow present.
    pub fn new(username: Option<&str>, password: Option<&str>, hash: Option<&str>) -> Self {
        let Some(username) = username.filter(|s| !s.is_empty()) else {
            return Self::Disabled;
        };

        if let Some(hash) = hash.filter(|s| !s.is_empty()) {
            return Self::Hashed {
                username: username.to_owned(),
                password_hash: hash.to_owned(),
            };
        }

        if let Some(pass) = password.filter(|s| !s.is_empty()) {
            return Self::PlainText {
                username: username.to_owned(),
                password: pass.to_owned(),
            };
        }

        Self::Disabled
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }

    /// Checks a `user:password` pair in constant time (plain text) or via Argon2 (hash).
    fn verify(&self, user: &str, pass: &str) -> bool {
        let (expected_user, password_ok) = match self {
            Self::Disabled => return true,
            Self::PlainText { username, password } => (
                username,
                pass.as_bytes().ct_eq(password.as_bytes()).unwrap_u8() == 1,
            ),
            Self::Hashed {
                username,
                password_hash,
            } => {
                let Ok(parsed_hash) = PasswordHash::new(password_hash) else {
                    tracing::error!("AUTH_PASSWORD_HASH is not a valid PHC-format hash");
                    return false;
                };
                (
                    username,
                    Argon2::default()
                        .verify_password(pass.as_bytes(), &parsed_hash)
                        .is_ok(),
                )
            }
        };
        let user_ok = user.as_bytes().ct_eq(expected_user.as_bytes()).unwrap_u8() == 1;
        user_ok && password_ok
    }
}

/// State for [`basic_auth_middleware`]: the credentials plus the database, which decides
/// whether a standard `/ics/...` path is public.
#[derive(Clone)]
pub struct BasicAuth {
    config: Arc<AuthConfig>,
    state: AppState,
}

impl BasicAuth {
    pub fn new(config: AuthConfig, state: AppState) -> Self {
        Self {
            config: Arc::new(config),
            state,
        }
    }
}

fn unauthorized() -> Response {
    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .header(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"caldav-ics-sync\""),
        )
        .body(axum::body::Body::from("Unauthorized"))
        .unwrap_or_else(|_| StatusCode::UNAUTHORIZED.into_response())
}

fn is_public_standard_ics(state: &AppState, ics_path: &str) -> bool {
    let db = match state.db.lock() {
        Ok(g) => g,
        Err(e) => {
            tracing::error!("DB lock poisoned in auth middleware: {}", e);
            return false;
        }
    };
    match caldav_ics_sync_api::db::is_public_standard_ics(&db, ics_path) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("DB error checking public ICS: {}", e);
            false
        }
    }
}

/// HTTP Basic Auth over everything (API, ICS feeds and the proxied UI), except the probes,
/// `/ics/public/...` feeds and standard `/ics/...` feeds marked public.
pub async fn basic_auth_middleware(
    State(auth): State<BasicAuth>,
    req: Request,
    next: Next,
) -> Response {
    if !auth.config.is_enabled() {
        return next.run(req).await;
    }

    let path = req.uri().path();

    if AUTH_EXEMPT_PATHS.contains(&path) || path.starts_with("/ics/public/") {
        return next.run(req).await;
    }

    if let Some(ics_path) = path.strip_prefix("/ics/")
        && is_public_standard_ics(&auth.state, ics_path)
    {
        return next.run(req).await;
    }

    let Some((req_user, req_pass)) = extract_credentials(&req) else {
        return unauthorized();
    };

    if !auth.config.verify(&req_user, &req_pass) {
        return unauthorized();
    }

    next.run(req).await
}

fn extract_credentials(req: &Request) -> Option<(String, String)> {
    let auth_header = req.headers().get(header::AUTHORIZATION)?;
    let auth_str = auth_header.to_str().ok()?;
    let encoded = auth_str.strip_prefix("Basic ")?;
    let decoded_bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let decoded = String::from_utf8(decoded_bytes).ok()?;
    let (user, pass) = decoded.split_once(':')?;
    Some((user.to_owned(), pass.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_values_count_as_unset() {
        assert!(!AuthConfig::new(None, Some("p"), None).is_enabled());
        assert!(!AuthConfig::new(Some(""), Some("p"), None).is_enabled());
        assert!(!AuthConfig::new(Some("u"), Some(""), Some("")).is_enabled());
        assert!(matches!(
            AuthConfig::new(Some("u"), Some("p"), None),
            AuthConfig::PlainText { .. }
        ));
    }

    #[test]
    fn plain_text_checks_user_and_password() {
        let auth = AuthConfig::new(Some("admin"), Some("secret"), None);
        assert!(auth.verify("admin", "secret"));
        assert!(!auth.verify("admin", "wrong"));
        assert!(!auth.verify("other", "secret"));
    }

    #[test]
    fn debug_output_never_contains_secrets() {
        let plain = AuthConfig::new(Some("admin"), Some("hunter2"), None);
        let hashed = AuthConfig::new(Some("admin"), None, Some("$argon2id$secret-hash"));
        for config in [plain, hashed] {
            let debug = format!("{config:?}");
            assert!(debug.contains("admin"));
            assert!(!debug.contains("hunter2") && !debug.contains("secret-hash"));
        }
    }
}
