use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use hyper::upgrade::OnUpgrade;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tower_governor::{
    GovernorLayer, governor::GovernorConfigBuilder, key_extractor::SmartIpKeyExtractor,
};

use crate::config::RateLimit;

type ProxyClient = Client<HttpConnector, Body>;

/// Everything the proxy fallback needs, resolved once at router-build time.
#[derive(Clone)]
struct ProxyCtx {
    base: Arc<str>,
    host: Option<HeaderValue>,
    client: ProxyClient,
}

impl ProxyCtx {
    fn new(proxy_url: &str) -> Self {
        // Resolve the upstream Host header once instead of re-parsing the proxy URL on
        // every single proxied request.
        let host = match proxy_url.parse::<hyper::Uri>() {
            Ok(uri) => uri.host().and_then(|host| {
                let value = match uri.port_u16() {
                    Some(port) => format!("{}:{}", host, port),
                    None => host.to_string(),
                };
                value.parse().ok()
            }),
            Err(e) => {
                tracing::warn!("Invalid proxy URL {}: {}", proxy_url, e);
                None
            }
        };

        Self {
            base: Arc::from(proxy_url),
            host,
            // Build the client once so its connection pool is reused across every
            // proxied request rather than allocating a fresh pool per request.
            client: Client::builder(TokioExecutor::new()).build_http(),
        }
    }
}

const DEV_HMR: [&str; 2] = ["/_next/hmr", "/_next/webpack-hmr"];
#[cfg(not(test))]
const UPGRADE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
#[cfg(test)]
const UPGRADE_WAIT: std::time::Duration = std::time::Duration::from_millis(200);
const DEV_ENDPOINTS: [&str; 9] = [
    "/__nextjs_attach-nodejs-inspector",
    "/__nextjs_devtools_config",
    "/__nextjs_disable_dev_indicator",
    "/__nextjs_launch-editor",
    "/__nextjs_original-stack-frame",
    "/__nextjs_original-stack-frames",
    "/__nextjs_restart_dev",
    "/__nextjs_server_status",
    "/__nextjs_source-map",
];

// The frontend only serves pages, so refuse anything else before it reaches Next.js:
// server action calls (`Next-Action`, the React2Shell probe shape), protocol upgrades
// other than the dev-server HMR socket, and methods other than GET/HEAD (except the
// dev overlay's own endpoints). The API under /api is routed separately and unaffected.
fn frontend_refusal(req: &Request) -> Option<Response> {
    let path = req.uri().path();
    let headers = req.headers();
    if headers.contains_key("next-action") {
        return Some(StatusCode::NOT_FOUND.into_response());
    }
    if headers.contains_key(hyper::header::UPGRADE) && !DEV_HMR.contains(&path) {
        return Some(StatusCode::NOT_FOUND.into_response());
    }
    match *req.method() {
        hyper::Method::GET | hyper::Method::HEAD => None,
        _ if DEV_ENDPOINTS.contains(&path) => None,
        _ => Some(
            (
                StatusCode::METHOD_NOT_ALLOWED,
                [(hyper::header::ALLOW, "GET, HEAD")],
            )
                .into_response(),
        ),
    }
}

async fn proxy_to_nextjs(proxy: ProxyCtx, mut req: Request) -> Response {
    if let Some(refused) = frontend_refusal(&req) {
        return refused;
    }
    let path = req.uri().path();
    let path_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(path);

    let new_uri = format!("{}{}", proxy.base, path_query);
    match new_uri.parse() {
        Ok(uri) => *req.uri_mut() = uri,
        Err(e) => {
            tracing::error!("Failed to parse URI {}: {}", new_uri, e);
            return (StatusCode::INTERNAL_SERVER_ERROR, "Invalid URI").into_response();
        }
    }

    if let Some(host) = proxy.host.clone() {
        req.headers_mut().insert(hyper::header::HOST, host);
    }

    // Take the client-side upgrade handle before forwarding so the two connections can be
    // spliced together if the frontend answers with a protocol upgrade (e.g. WebSockets,
    // including the Next.js dev-server HMR socket).
    let client_upgrade = req.extensions_mut().remove::<OnUpgrade>();

    // An upgrade the frontend never answers (e.g. the dev HMR socket against a production
    // Next.js server) would otherwise hold the connection open indefinitely.
    let sent = proxy.client.request(req);
    let answered = match client_upgrade {
        Some(_) => match tokio::time::timeout(UPGRADE_WAIT, sent).await {
            Ok(answered) => answered,
            Err(_) => return StatusCode::GATEWAY_TIMEOUT.into_response(),
        },
        None => sent.await,
    };

    match answered {
        Ok(mut response) => {
            if response.status() == StatusCode::SWITCHING_PROTOCOLS
                && let Some(client_upgrade) = client_upgrade
            {
                let backend_upgrade = hyper::upgrade::on(&mut response);
                tokio::spawn(async move {
                    match (client_upgrade.await, backend_upgrade.await) {
                        (Ok(client_io), Ok(backend_io)) => {
                            let mut client_io = TokioIo::new(client_io);
                            let mut backend_io = TokioIo::new(backend_io);
                            let _ = tokio::io::copy_bidirectional(&mut client_io, &mut backend_io)
                                .await;
                        }
                        (Err(e), _) | (_, Err(e)) => tracing::error!("Upgrade error: {}", e),
                    }
                });
            }
            response.into_response()
        }
        Err(e) => {
            tracing::error!("Proxy error: {}", e);
            (StatusCode::BAD_GATEWAY, "Server not available").into_response()
        }
    }
}

fn ics_response(result: anyhow::Result<Option<String>>) -> Response {
    match result {
        Ok(Some(content)) => Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", "text/calendar")
            .body(axum::body::Body::from(content))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Ok(None) => (StatusCode::NOT_FOUND, "ICS not found").into_response(),
        Err(e) => {
            tracing::error!("Error serving ICS: {}", e);
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal error").into_response()
        }
    }
}

async fn serve_ics(
    State(state): State<crate::api::AppState>,
    axum::extract::Path(path): axum::extract::Path<String>,
) -> Response {
    let Ok(db) = state.db.lock() else {
        tracing::error!("DB lock poisoned serving ICS /{}", path);
        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal error").into_response();
    };
    ics_response(crate::db::get_ics_data_by_path(&db, &path))
}

async fn serve_public_ics(
    State(state): State<crate::api::AppState>,
    axum::extract::Path(path): axum::extract::Path<String>,
) -> Response {
    if path.contains("..") || path.starts_with('/') {
        return (StatusCode::BAD_REQUEST, "Invalid path").into_response();
    }
    let Ok(db) = state.db.lock() else {
        tracing::error!("DB lock poisoned serving public ICS /{}", path);
        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal error").into_response();
    };
    ics_response(crate::db::get_ics_data_by_public_path(&db, &path))
}

fn apply_rate_limit(
    router: Router<crate::api::AppState>,
    limit: RateLimit,
) -> Router<crate::api::AppState> {
    // `GovernorConfigBuilder::per_second(n)` sets the token *replenish interval* to n
    // seconds (so `per_second(2)` means one request every 2s, i.e. 0.5 req/s) — the
    // opposite of what the name suggests. Configure the interval in milliseconds so
    // `RATE_LIMIT_PER_SECOND` means what it says.
    let replenish_ms = (1000 / limit.per_second.max(1)).max(1);
    let builder = || {
        let mut b = GovernorConfigBuilder::default();
        b.per_millisecond(replenish_ms).burst_size(limit.burst);
        b
    };

    if limit.trust_proxy {
        let conf = builder()
            .key_extractor(SmartIpKeyExtractor)
            .finish()
            .expect("invalid rate limit config");
        router.layer(GovernorLayer::new(conf))
    } else {
        let conf = builder().finish().expect("invalid rate limit config");
        router.layer(GovernorLayer::new(conf))
    }
}

pub async fn register_routes(
    state: crate::api::AppState,
    proxy_url: &str,
    rate_limit: Option<RateLimit>,
) -> Router {
    let api_routes = crate::api::routes();
    let proxy = ProxyCtx::new(proxy_url);

    let mut routes = Router::new()
        .nest("/api", api_routes)
        .route("/ics/public/{*path}", get(serve_public_ics))
        .route("/ics/{*path}", get(serve_ics));

    // Applied before the fallback is registered so it covers only the API and ICS
    // routes — a single UI page load pulls dozens of static assets through the proxy
    // fallback and would otherwise exhaust the bucket immediately.
    if let Some(limit) = rate_limit {
        routes = apply_rate_limit(routes, limit);
    }

    routes.with_state(state).fallback(move |req: Request| {
        let proxy = proxy.clone();
        async move { proxy_to_nextjs(proxy, req).await }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, path: &str, headers: &[(&str, &str)]) -> Request {
        let mut builder = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        builder.body(Body::empty()).expect("request")
    }

    fn status(r: Request) -> Option<StatusCode> {
        frontend_refusal(&r).map(|res| res.status())
    }

    #[test]
    fn the_frontend_proxy_only_forwards_page_traffic() {
        assert_eq!(status(req("GET", "/", &[])), None);
        assert_eq!(status(req("HEAD", "/wasm", &[("rsc", "1")])), None);
        for hmr in DEV_HMR {
            assert_eq!(status(req("GET", hmr, &[("upgrade", "websocket")])), None);
        }
        assert_eq!(
            status(req("POST", "/__nextjs_original-stack-frames", &[])),
            None
        );
        for probe in [
            req("POST", "/", &[("next-action", "x")]),
            req(
                "GET",
                "/",
                &[("next-action", "71039463937fee66205500a659a835c340716e9a")],
            ),
            req("GET", "/", &[("upgrade", "websocket")]),
            req("GET", "/x", &[("upgrade", "h2c")]),
        ] {
            assert_eq!(status(probe), Some(StatusCode::NOT_FOUND));
        }
        for sneaky in [
            "/__nextjs_x/../",
            "/__nextjs_source-map/../../",
            "/__nextjs_source%2Dmap",
            "/__nextjs_",
        ] {
            assert_eq!(
                status(req("POST", sneaky, &[])),
                Some(StatusCode::METHOD_NOT_ALLOWED)
            );
        }
        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            assert_eq!(
                status(req(method, "/", &[])),
                Some(StatusCode::METHOD_NOT_ALLOWED)
            );
        }
    }

    async fn silent_frontend() -> (Arc<str>, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url: Arc<str> = Arc::from(format!("http://{}", listener.local_addr().expect("addr")));
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                open.push(socket);
            }
        });
        (url, held)
    }

    #[tokio::test]
    async fn a_stray_upgrade_does_not_hold_the_proxy_open() {
        let (url, held) = silent_frontend().await;
        let proxy = ProxyCtx::new(&url);
        let mut upgrade = req(
            "GET",
            DEV_HMR[0],
            &[("upgrade", "websocket"), ("connection", "upgrade")],
        );
        let on = hyper::upgrade::on(&mut upgrade);
        upgrade.extensions_mut().insert(on);
        let res = tokio::time::timeout(UPGRADE_WAIT * 5, proxy_to_nextjs(proxy.clone(), upgrade))
            .await
            .expect("answered before the client gave up");
        assert_eq!(res.status(), StatusCode::GATEWAY_TIMEOUT);
        let page = proxy_to_nextjs(proxy, req("GET", "/", &[]));
        assert!(
            tokio::time::timeout(UPGRADE_WAIT * 2, page).await.is_err(),
            "ordinary pages keep waiting for a slow frontend"
        );
        held.abort();
    }
}
