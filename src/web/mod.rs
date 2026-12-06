pub mod api;

use axum::Router;
use tower_http::cors::CorsLayer;

use crate::web::api::{api_router, ApiState};

/// Constrói o router completo unindo SPA/API REST (`/`, `/api/*`, `/healthz`).
pub fn build_app_router(api_state: ApiState) -> Router {
    api_router(api_state).layer(CorsLayer::permissive())
}
