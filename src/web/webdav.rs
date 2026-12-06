use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderValue, Method, Request, Response, StatusCode};
use axum::routing::any;
use axum::Router;
use dav_server::localfs::LocalFs;
use dav_server::memls::MemLs;
use dav_server::DavHandler;
use tokio::sync::Notify;

use crate::domain::job::is_supported_audio_filename;
use crate::infra::auth::{extract_web_user, parse_basic_auth, AuthError, CachedLdapAuth};
use crate::infra::config::AppConfig;
use crate::infra::db::Database;

/// Estado compartilhado do endpoint WebDAV por usuária.
#[derive(Clone)]
pub struct WebDavState {
    pub cfg: Arc<AppConfig>,
    pub db: Arc<Database>,
    pub ldap: Arc<CachedLdapAuth>,
    pub queue_notify: Arc<Notify>,
    handlers: Arc<Mutex<HashMap<String, DavHandler>>>,
}

impl WebDavState {
    /// Cria o estado WebDAV mantendo handlers isolados por usuária.
    #[must_use]
    pub fn new(
        cfg: Arc<AppConfig>,
        db: Arc<Database>,
        ldap: Arc<CachedLdapAuth>,
        queue_notify: Arc<Notify>,
    ) -> Self {
        Self {
            cfg,
            db,
            ldap,
            queue_notify,
            handlers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn handler_for_user(
        &self,
        username: &str,
        entrada_dir: &std::path::Path,
    ) -> Result<DavHandler, StatusCode> {
        let mut guard = self
            .handlers
            .lock()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if let Some(existing) = guard.get(username) {
            return Ok(existing.clone());
        }
        let fs = LocalFs::new(entrada_dir, false, false, false);
        let handler = DavHandler::builder()
            .filesystem(fs)
            .locksystem(MemLs::new())
            .strip_prefix("/dav")
            .build_handler();
        guard.insert(username.to_string(), handler.clone());
        Ok(handler)
    }
}

/// Constrói o sub-router Axum para `/dav`, `/dav/` e `/dav/{*path}`.
pub fn webdav_router(
    cfg: Arc<AppConfig>,
    db: Arc<Database>,
    ldap: Arc<CachedLdapAuth>,
    queue_notify: Arc<Notify>,
) -> Router {
    let state = WebDavState::new(cfg, db, ldap, queue_notify);
    Router::new()
        .route("/dav", any(handle_webdav))
        .route("/dav/", any(handle_webdav))
        .route("/dav/{*path}", any(handle_webdav))
        .with_state(state)
}

async fn handle_webdav(State(state): State<WebDavState>, req: Request<Body>) -> Response<Body> {
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
        .unwrap_or_else(|| IpAddr::from([127, 0, 0, 1]));

    let username = if req
        .headers()
        .contains_key(&state.cfg.auth.proxy_user_header)
    {
        match extract_web_user(&state.cfg.auth, peer_ip, req.headers()) {
            Ok(user) => user.username,
            Err(AuthError::UntrustedProxy) => return status_response(StatusCode::FORBIDDEN),
            Err(_) => return unauthorized_response(),
        }
    } else {
        let auth_header = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let Some((login, pass)) = auth_header.and_then(parse_basic_auth) else {
            return unauthorized_response();
        };
        match state.ldap.authenticate(&login, &pass).await {
            Ok(Some(uid)) => uid,
            Ok(None) => return unauthorized_response(),
            Err(err) => {
                tracing::error!(error = %err, "erro ao autenticar usuária WebDAV no LLDAP");
                return Response::builder()
                    .status(StatusCode::BAD_GATEWAY)
                    .body(Body::from("Erro de comunicação com diretório LDAP"))
                    .unwrap_or_else(|_| Response::new(Body::empty()));
            }
        }
    };

    if let Err(err) = state
        .db
        .ensure_user(&username, None, None, &state.cfg.default_speaker_label)
    {
        tracing::error!(%username, error = %err, "erro ao provisionar usuária no SQLite");
        return status_response(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let Ok(user_dirs) = state.cfg.ensure_user_dirs(&username) else {
        return status_response(StatusCode::INTERNAL_SERVER_ERROR);
    };

    let Ok(handler) = state.handler_for_user(&username, &user_dirs.entrada) else {
        return status_response(StatusCode::INTERNAL_SERVER_ERROR);
    };

    let is_put = req.method() == Method::PUT;
    let put_path = req.uri().path().to_string();

    let dav_resp = handler.handle(req).await;
    let (parts, dav_body) = dav_resp.into_parts();
    let status = parts.status;

    if is_put && status.is_success() {
        if let Some(rel_name) = extract_filename_from_dav_path(&put_path) {
            if is_supported_audio_filename(rel_name) {
                let target_file = user_dirs.entrada.join(rel_name);
                if let Ok(meta) = tokio::fs::metadata(&target_file).await {
                    if meta.len() > 0 {
                        if let Err(err) = state.db.enqueue_job(&username, rel_name) {
                            tracing::error!(%username, file = %rel_name, error = %err, "falha ao enfileirar áudio via WebDAV");
                        } else {
                            state.queue_notify.notify_one();
                        }
                    }
                }
            }
        }
    }

    Response::from_parts(parts, Body::new(dav_body))
}

fn extract_filename_from_dav_path(uri_path: &str) -> Option<&str> {
    let stripped = uri_path.strip_prefix("/dav")?.trim_start_matches('/');
    if stripped.is_empty() || stripped.contains('/') {
        return None;
    }
    Some(stripped)
}

fn unauthorized_response() -> Response<Body> {
    let mut resp = Response::new(Body::from("Autenticação WebDAV necessária"));
    *resp.status_mut() = StatusCode::UNAUTHORIZED;
    resp.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"Gralha WebDAV\""),
    );
    resp
}

fn status_response(status: StatusCode) -> Response<Body> {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = status;
    resp
}
