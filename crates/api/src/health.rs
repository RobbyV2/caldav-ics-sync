use crate::{AppState, ErrorResponse};
use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

#[derive(Serialize, ToSchema)]
pub struct ReadyResponse {
    pub status: String,
}

#[derive(Serialize, ToSchema)]
pub struct DetailedHealthResponse {
    pub status: String,
    pub version: String,
    pub uptime_seconds: u64,
    pub source_count: usize,
    pub db_ok: bool,
}

/// Liveness: the process is up and serving requests.
#[utoipa::path(get, tag = "health", path = "/api/health", responses((status = 200, body = HealthResponse)))]
pub async fn health() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(HealthResponse {
            status: "ok".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        }),
    )
}

/// Readiness: the database answers queries.
#[utoipa::path(
    get,
    tag = "health",
    path = "/api/ready",
    responses(
        (status = 200, body = ReadyResponse),
        (status = 503, description = "Database not ready", body = ErrorResponse)
    )
)]
pub async fn ready(
    State(state): State<AppState>,
) -> Result<Json<ReadyResponse>, (StatusCode, Json<ErrorResponse>)> {
    let unavailable = |error: String| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse { error }),
        )
    };
    let db = state
        .db
        .lock()
        .map_err(|_| unavailable("database lock poisoned".into()))?;
    db.query_row("SELECT 1", [], |_| Ok(()))
        .map_err(|e| unavailable(e.to_string()))?;
    Ok(Json(ReadyResponse {
        status: "ready".into(),
    }))
}

#[utoipa::path(get, tag = "health", path = "/api/health/detailed", responses((status = 200, body = DetailedHealthResponse)))]
pub async fn health_detailed(State(state): State<AppState>) -> impl IntoResponse {
    let (source_count, db_ok) = match state.db.lock() {
        Ok(db) => match crate::db::list_sources(&db) {
            Ok(sources) => (sources.len(), true),
            Err(_) => (0, false),
        },
        Err(_) => (0, false),
    };
    let uptime = state.start_time.elapsed().as_secs();
    (
        StatusCode::OK,
        Json(DetailedHealthResponse {
            status: if db_ok { "ok" } else { "degraded" }.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            uptime_seconds: uptime,
            source_count,
            db_ok,
        }),
    )
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/health/detailed", get(health_detailed))
        .route("/ready", get(ready))
}
