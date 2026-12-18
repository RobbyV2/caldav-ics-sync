use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroU64};

use caldav_ics_sync_api::{AppState, db};
use caldav_ics_sync_server::build_router;
use caldav_ics_sync_server::client_ip::TrustedProxies;
use caldav_ics_sync_server::config::{AppConfig, ProxyTarget, RateLimit, RuntimeMode};

/// Port nothing is listening on, so proxied requests fail fast with 502.
const PROXY_URL: &str = "http://127.0.0.1:19999";

fn test_state() -> AppState {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    db::init_db(&conn).unwrap();
    AppState::new(conn)
}

fn limit(per_second: u64, burst: u32) -> Option<RateLimit> {
    Some(RateLimit {
        per_second: NonZeroU64::new(per_second).unwrap(),
        burst: NonZeroU32::new(burst).unwrap(),
    })
}

/// Serve the router on an ephemeral port with connect info, as `main` does. The rate
/// limiter keys on the peer address, so it only works through a real socket.
async fn spawn_server(
    rate_limit: Option<RateLimit>,
    trusted_proxies: TrustedProxies,
) -> SocketAddr {
    let config = AppConfig {
        mode: RuntimeMode::Full {
            proxy_target: ProxyTarget::parse(PROXY_URL).unwrap(),
        },
        rate_limit,
        trusted_proxies,
        ..AppConfig::for_tests()
    };
    let app = build_router(&config, test_state()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    addr
}

async fn get_status(client: &reqwest::Client, url: &str) -> u16 {
    client.get(url).send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn rate_limit_rejects_burst_and_allows_first_request() {
    let addr = spawn_server(limit(1, 2), TrustedProxies::None).await;

    let client = reqwest::Client::new();
    let url = format!("http://{}/api/health", addr);

    let mut statuses = Vec::new();
    for _ in 0..8 {
        statuses.push(get_status(&client, &url).await);
    }

    assert_eq!(
        statuses[0], 200,
        "first request must be served, got {:?}",
        statuses
    );
    assert!(
        statuses.contains(&429),
        "a burst of 8 requests against burst=2 must be throttled, got {:?}",
        statuses
    );
}

#[tokio::test]
async fn throttled_responses_carry_retry_after() {
    let addr = spawn_server(limit(1, 1), TrustedProxies::None).await;

    let client = reqwest::Client::new();
    let url = format!("http://{}/ics/anything.ics", addr);
    client.get(&url).send().await.unwrap();
    let res = client.get(&url).send().await.unwrap();

    assert_eq!(res.status().as_u16(), 429, "/ics is rate limited too");
    assert!(res.headers().contains_key("retry-after"));
}

#[tokio::test]
async fn rate_limit_disabled_by_default() {
    let addr = spawn_server(None, TrustedProxies::None).await;

    let client = reqwest::Client::new();
    let url = format!("http://{}/api/health", addr);

    for _ in 0..20 {
        assert_eq!(get_status(&client, &url).await, 200);
    }
}

/// The limiter is registered before the proxy fallback so it covers only /api and /ics.
/// A single page load pulls dozens of assets through the fallback, which would otherwise
/// drain the bucket and lock out the API.
#[tokio::test]
async fn rate_limit_does_not_cover_proxy_fallback() {
    let addr = spawn_server(limit(1, 1), TrustedProxies::None).await;

    let client = reqwest::Client::new();

    // Drain the bucket.
    let api_url = format!("http://{}/api/health", addr);
    for _ in 0..5 {
        get_status(&client, &api_url).await;
    }
    assert_eq!(
        get_status(&client, &api_url).await,
        429,
        "bucket should be drained"
    );

    // The fallback still reaches the (absent) frontend rather than being throttled.
    let asset_url = format!("http://{}/some-static-asset.js", addr);
    for _ in 0..5 {
        assert_eq!(
            get_status(&client, &asset_url).await,
            502,
            "proxy fallback must not be rate limited"
        );
    }
}

/// `RATE_LIMIT_PER_SECOND` is a request rate, not a replenish interval in seconds.
#[tokio::test]
async fn rate_limit_replenishes_at_configured_rate() {
    let addr = spawn_server(limit(20, 1), TrustedProxies::None).await;

    let client = reqwest::Client::new();
    let url = format!("http://{}/api/health", addr);

    // Drain the single-token bucket.
    get_status(&client, &url).await;

    // At 20 req/s a token replenishes every 50ms. Had the interval been misread as
    // 20 seconds, nothing would be available here.
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;

    assert_eq!(
        get_status(&client, &url).await,
        200,
        "a token should have replenished within 250ms at 20 req/s"
    );
}

/// Behind a trusted proxy, each forwarded client gets its own bucket; without
/// TRUSTED_PROXIES the same forged header is ignored and everyone shares the peer's bucket.
#[tokio::test]
async fn forwarded_clients_get_their_own_bucket_only_from_trusted_proxies() {
    let client = reqwest::Client::new();
    let get_as = |addr: SocketAddr, ip: &'static str| {
        let client = client.clone();
        async move {
            client
                .get(format!("http://{addr}/api/health"))
                .header("x-forwarded-for", ip)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };

    let trusted = spawn_server(limit(1, 1), TrustedProxies::parse("127.0.0.1").unwrap()).await;
    assert_eq!(get_as(trusted, "198.51.100.1").await, 200);
    assert_eq!(get_as(trusted, "198.51.100.2").await, 200);
    assert_eq!(get_as(trusted, "198.51.100.1").await, 429);

    let untrusted = spawn_server(limit(1, 1), TrustedProxies::None).await;
    assert_eq!(get_as(untrusted, "198.51.100.1").await, 200);
    assert_eq!(get_as(untrusted, "198.51.100.2").await, 429);
}

/// The limiter sits outside Basic Auth, so password guessing is throttled like any other
/// request: rejected credentials still use up the client's budget.
#[tokio::test]
async fn failed_logins_are_rate_limited() {
    let config = AppConfig {
        rate_limit: limit(1, 3),
        auth: caldav_ics_sync_server::auth::AuthConfig::PlainText {
            username: "admin".into(),
            password: "secret".into(),
        },
        ..AppConfig::for_tests()
    };
    let app = build_router(&config, test_state()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let client = reqwest::Client::new();
    let mut statuses = Vec::new();
    for _ in 0..6 {
        let res = client
            .get(format!("http://{addr}/api/sources"))
            .basic_auth("admin", Some("guess"))
            .send()
            .await
            .unwrap();
        statuses.push(res.status().as_u16());
    }
    assert_eq!(&statuses[..3], &[401, 401, 401], "got {statuses:?}");
    assert!(statuses[3..].iter().all(|s| *s == 429), "got {statuses:?}");
}
