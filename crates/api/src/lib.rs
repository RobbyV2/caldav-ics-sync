//! HTTP API: handlers, DTOs, the OpenAPI contract (`openapi.json`), the SQLite store ([`db`])
//! and the CalDAV/ICS sync engine ([`sync`], [`reverse_sync`], [`auto_sync`]).

use std::sync::{Arc, Mutex};

use axum::Router;
use serde::Serialize;
use utoipa::ToSchema;

use crate::auto_sync::AutoSyncRegistry;

pub mod auto_sync;
pub mod db;
pub mod destinations;
pub mod health;
pub mod openapi;
pub mod reverse_sync;
pub mod source_paths;
pub mod sources;
pub mod sync;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Mutex<rusqlite::Connection>>,
    pub start_time: std::time::Instant,
    pub sync_tasks: AutoSyncRegistry,
}

impl AppState {
    /// State around an initialized connection, with an empty auto-sync registry.
    pub fn new(conn: rusqlite::Connection) -> Self {
        Self {
            db: Arc::new(Mutex::new(conn)),
            start_time: std::time::Instant::now(),
            sync_tasks: auto_sync::new_registry(),
        }
    }
}

/// Error body for failures outside the resource handlers (rate limiting, readiness).
#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorResponse {
    pub error: String,
}

/// All `/api/*` routes (mount under `/api`).
pub fn routes(swagger_ui: bool) -> Router<AppState> {
    Router::new()
        .merge(sources::routes())
        .merge(source_paths::routes())
        .merge(destinations::routes())
        .merge(health::routes())
        .merge(openapi::routes(swagger_ui))
}
