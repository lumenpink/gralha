pub mod api;
pub mod webdav;

use std::sync::Arc;

use axum::Router;
use tokio::sync::Notify;
use tower_http::cors::CorsLayer;

use crate::infra::auth::CachedLdapAuth;
use crate::web::api::{api_router, ApiState};
use crate::web::webdav::webdav_router;

/// Constrói o router completo unindo SPA/API REST (`/`, `/api/*`, `/healthz`) e WebDAV (`/dav/*`).
pub fn build_app_router(
    api_state: ApiState,
    ldap: Arc<CachedLdapAuth>,
    queue_notify: Arc<Notify>,
) -> Router {
    let dav = webdav_router(
        Arc::clone(&api_state.cfg),
        Arc::clone(&api_state.db),
        ldap,
        queue_notify,
    );
    api_router(api_state)
        .merge(dav)
        .layer(CorsLayer::permissive())
}
