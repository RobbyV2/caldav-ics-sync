use std::net::SocketAddr;

use caldav_ics_sync_api::{AppState, db};
use caldav_ics_sync_server::build_router;
use caldav_ics_sync_server::config::AppConfig;

fn test_state() -> AppState {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    db::init_db(&conn).unwrap();
    AppState::new(conn)
}

async fn spawn_server(swagger_ui: bool) -> SocketAddr {
    let config = AppConfig {
        swagger_ui,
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

#[tokio::test]
async fn serves_openapi_spec() {
    let addr = spawn_server(true).await;
    let res = reqwest::get(format!("http://{}/api/openapi.json", addr))
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    let spec: serde_json::Value = res.json().await.unwrap();
    assert_eq!(spec["info"]["title"], "CalDAV/ICS Sync API");
    assert!(
        spec["paths"]["/api/sources"].is_object(),
        "spec should document the sources endpoint"
    );
}

#[tokio::test]
async fn serves_swagger_ui_with_pinned_assets() {
    let addr = spawn_server(true).await;
    for path in ["/api/swagger-ui", "/api/swagger-ui/"] {
        let res = reqwest::get(format!("http://{addr}{path}")).await.unwrap();

        assert_eq!(res.status(), 200);
        let body = res.text().await.unwrap();
        assert!(
            body.contains("swagger-ui") && body.contains("integrity=\"sha384-"),
            "expected the Swagger UI page, got: {}",
            &body[..body.len().min(200)]
        );
    }

    let init = reqwest::get(format!("http://{addr}/api/swagger-ui/init.js"))
        .await
        .unwrap();
    assert_eq!(init.status(), 200);
    assert!(init.text().await.unwrap().contains("/api/openapi.json"));
}

#[tokio::test]
async fn swagger_ui_can_be_disabled() {
    let addr = spawn_server(false).await;
    let ui = reqwest::get(format!("http://{addr}/api/swagger-ui"))
        .await
        .unwrap();
    assert_eq!(ui.status(), 404);

    let spec = reqwest::get(format!("http://{addr}/api/openapi.json"))
        .await
        .unwrap();
    assert_eq!(spec.status(), 200, "the raw spec stays available");
}
