use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt as _;
use tower::ServiceExt as _;
use tower_http::services::ServeFile;

use crate::domain::job::is_supported_audio_filename;
use crate::domain::ports::{Embedder, Summarizer};
use crate::domain::transcript::{render_formatted_txt, render_raw_txt, TranscriptDocument};
use crate::domain::user::{UserPreferences, Username};
use crate::infra::auth::{extract_web_user, AuthError, AuthenticatedUser};
use crate::infra::config::AppConfig;
use crate::infra::db::Database;
use crate::infra::log_buffer::LogBuffer;
use crate::infra::telemetry::TelemetryHub;
use crate::pipeline::summarize::summarize_lesson_on_disk;

const INDEX_HTML_TEMPLATE: &str = include_str!("assets/index.html");
const STYLE_CSS: &str = include_str!("assets/style.css");
const APP_JS: &str = include_str!("assets/app.js");
const VERSION_FULL: &str = include_str!("../../VERSION");

/// Estado compartilhado pelos endpoints Web/API do Gralha.
#[derive(Clone)]
pub struct ApiState {
    pub cfg: Arc<AppConfig>,
    pub db: Arc<Database>,
    pub telemetry: TelemetryHub,
    pub embedder: Arc<dyn Embedder>,
    pub summarizer: Arc<dyn Summarizer>,
    pub log_buffer: LogBuffer,
    pub queue_notify: Arc<Notify>,
    pub http_client: reqwest::Client,
}

#[derive(Serialize)]
struct MeResponse {
    username: String,
    display_name: Option<String>,
    email: Option<String>,
    is_admin: bool,
    dominant_speaker_label: String,
    webdav_path: &'static str,
}

#[derive(Deserialize)]
struct UpdatePreferencesReq {
    dominant_speaker_label: String,
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct TxtQuery {
    mode: Option<String>,
    download: Option<u8>,
}

#[derive(Deserialize)]
struct LogsQuery {
    tail: Option<usize>,
}

#[derive(Deserialize)]
struct InternalIngestReq {
    user_id: String,
    sha256: String,
    #[serde(default)]
    file_id: Option<serde_json::Value>,
    filename: String,
}

#[derive(Serialize)]
struct JsonLessonResponse {
    dominant_speaker_label: String,
    document: TranscriptDocument,
}

/// Constrói as rotas da SPA, `/healthz`, `/api/*` e `/api/admin/*`.
pub fn api_router(state: ApiState) -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/assets/style.css", get(serve_css))
        .route("/assets/app.js", get(serve_js))
        .route("/healthz", get(healthz))
        .route("/api/me", get(get_me))
        .route("/api/me/preferences", patch(patch_preferences))
        .route("/api/status/stream", get(status_stream))
        .route("/api/search", get(search_lessons))
        .route("/api/lessons", get(list_lessons))
        .route("/api/lessons/{stem}/json", get(get_lesson_json))
        .route("/api/lessons/{stem}/txt", get(get_lesson_txt))
        .route("/api/lessons/{stem}/summary", get(get_lesson_summary))
        .route("/api/lessons/{stem}/summarize", post(post_lesson_summarize))
        .route("/api/audio/{filename}", get(stream_audio))
        .route("/api/internal/ingest", post(post_internal_ingest))
        .route("/api/admin/logs", get(admin_logs))
        .route("/api/admin/queue", get(admin_queue))
        .route("/api/admin/health", get(admin_health))
        .with_state(state)
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "version": VERSION_FULL.trim()
    }))
}

async fn serve_index() -> Html<String> {
    let full = VERSION_FULL.trim();
    let short = full.split(['-', '+']).next().unwrap_or(full);
    let rendered = INDEX_HTML_TEMPLATE
        .replace("{{VERSION_SHORT}}", &format!("v{short}"))
        .replace("{{VERSION_FULL}}", full);
    Html(rendered)
}

async fn serve_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    )
}

async fn serve_js() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        APP_JS,
    )
}

fn peer_ip_from_headers_or_ext(req: &Request<Body>) -> IpAddr {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
        .unwrap_or_else(|| IpAddr::from([127, 0, 0, 1]))
}

fn authenticate_request(
    state: &ApiState,
    peer_ip: IpAddr,
    headers: &HeaderMap,
) -> Result<AuthenticatedUser, (StatusCode, String)> {
    let user = extract_web_user(&state.cfg.auth, peer_ip, headers).map_err(|e| match e {
        AuthError::UntrustedProxy => (StatusCode::FORBIDDEN, e.to_string()),
        AuthError::Unauthenticated | AuthError::InvalidUsername => {
            (StatusCode::UNAUTHORIZED, e.to_string())
        }
    })?;
    state
        .db
        .ensure_user(
            &user.username,
            user.display_name.as_deref(),
            user.email.as_deref(),
            &state.cfg.default_speaker_label,
        )
        .map_err(internal_err)?;
    state
        .cfg
        .ensure_user_dirs(&user.username)
        .map_err(internal_err)?;
    Ok(user)
}

struct PeerIp(IpAddr);

impl<S> FromRequestParts<S> for PeerIp
where
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip())
            .unwrap_or_else(|| IpAddr::from([127, 0, 0, 1]));
        Ok(Self(ip))
    }
}

fn auth_from_parts(
    state: &ApiState,
    peer_ip: PeerIp,
    headers: &HeaderMap,
) -> Result<AuthenticatedUser, (StatusCode, String)> {
    authenticate_request(state, peer_ip.0, headers)
}

async fn get_me(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
) -> Result<Json<MeResponse>, (StatusCode, String)> {
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    let rec = state
        .db
        .get_user(&user.username)
        .map_err(internal_err)?
        .ok_or((StatusCode::NOT_FOUND, "usuária não encontrada".to_string()))?;

    Ok(Json(MeResponse {
        username: user.username,
        display_name: rec.display_name,
        email: rec.email,
        is_admin: user.is_admin,
        dominant_speaker_label: rec.dominant_speaker_label,
        webdav_path: "/dav/",
    }))
}

async fn patch_preferences(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
    Json(body): Json<UpdatePreferencesReq>,
) -> Result<Json<UserPreferences>, (StatusCode, String)> {
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    let prefs = UserPreferences::with_speaker_label(&body.dominant_speaker_label)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    state
        .db
        .update_speaker_label(&user.username, &prefs.dominant_speaker_label)
        .map_err(internal_err)?;
    Ok(Json(prefs))
}

async fn status_stream(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>, (StatusCode, String)>
{
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    let hub = state.telemetry.clone();
    let uid = user.username;

    let initial_event = hub.latest();
    let initial_visible = if hub.is_visible_to(&initial_event, &uid) {
        initial_event
    } else {
        crate::infra::telemetry::TelemetryEvent::Idle
    };
    let initial_stream = tokio_stream::once(Ok(
        Event::default().data(serde_json::to_string(&initial_visible).unwrap_or_default())
    ));

    let live_stream = BroadcastStream::new(hub.subscribe()).filter_map(move |res| {
        let ev = res.ok()?;
        if !hub.is_visible_to(&ev, &uid) {
            return None;
        }
        let json = serde_json::to_string(&ev).ok()?;
        Some(Ok(Event::default().data(json)))
    });

    Ok(Sse::new(initial_stream.chain(live_stream))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn search_lessons(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    let q = query.q.trim().to_string();
    if q.is_empty() {
        return Ok(Json(serde_json::json!([])));
    }
    let embedder = Arc::clone(&state.embedder);
    let vecs = tokio::task::spawn_blocking(move || embedder.embed_batch(&[q]))
        .await
        .map_err(internal_err)?
        .map_err(internal_str_err)?;
    let q_vec = vecs.into_iter().next().unwrap_or_default();
    let limit = query.limit.unwrap_or(5).clamp(1, 20);
    let hits = state
        .db
        .search_chunks_for_user(&user.username, &q_vec, limit)
        .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(hits).map_err(internal_err)?))
}

async fn list_lessons(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    let lessons = state
        .db
        .list_lessons_for_user(&user.username)
        .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(lessons).map_err(internal_err)?))
}

async fn get_lesson_json(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
    Path(stem): Path<String>,
) -> Result<Json<JsonLessonResponse>, (StatusCode, String)> {
    validate_safe_segment(&stem)?;
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    let dirs = state
        .cfg
        .ensure_user_dirs(&user.username)
        .map_err(internal_err)?;
    let path = dirs.transcricoes_json.join(format!("{stem}.json"));
    if !path.is_file() {
        return Err((StatusCode::NOT_FOUND, "aula não encontrada".to_string()));
    }
    let raw = tokio::fs::read_to_string(&path)
        .await
        .map_err(internal_err)?;
    let doc: TranscriptDocument = serde_json::from_str(&raw).map_err(internal_err)?;
    let label = state
        .db
        .get_user(&user.username)
        .map_err(internal_err)?
        .map(|u| u.dominant_speaker_label)
        .unwrap_or_else(|| state.cfg.default_speaker_label.clone());
    Ok(Json(JsonLessonResponse {
        dominant_speaker_label: label,
        document: doc,
    }))
}

async fn get_lesson_txt(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
    Path(stem): Path<String>,
    Query(query): Query<TxtQuery>,
) -> Result<Response, (StatusCode, String)> {
    validate_safe_segment(&stem)?;
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    let dirs = state
        .cfg
        .ensure_user_dirs(&user.username)
        .map_err(internal_err)?;
    let mode = query.mode.as_deref().unwrap_or("formatted");
    let json_path = dirs.transcricoes_json.join(format!("{stem}.json"));

    let text = if json_path.is_file() {
        let raw = tokio::fs::read_to_string(&json_path)
            .await
            .map_err(internal_err)?;
        let doc: TranscriptDocument = serde_json::from_str(&raw).map_err(internal_err)?;
        if mode == "raw" {
            render_raw_txt(&doc.segmentos)
        } else {
            let label = state
                .db
                .get_user(&user.username)
                .map_err(internal_err)?
                .map(|u| u.dominant_speaker_label)
                .unwrap_or_else(|| state.cfg.default_speaker_label.clone());
            render_formatted_txt(&doc.segmentos, &label)
        }
    } else {
        let suffix = if mode == "raw" { "_puro.txt" } else { ".txt" };
        let txt_path = dirs.transcricoes_txt.join(format!("{stem}{suffix}"));
        if !txt_path.is_file() {
            return Err((
                StatusCode::NOT_FOUND,
                "transcrição não encontrada".to_string(),
            ));
        }
        tokio::fs::read_to_string(&txt_path)
            .await
            .map_err(internal_err)?
    };

    let mut resp = Response::new(Body::from(text));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    if query.download == Some(1) {
        let fname = if mode == "raw" {
            format!("{stem}_puro.txt")
        } else {
            format!("{stem}.txt")
        };
        if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{fname}\"")) {
            resp.headers_mut().insert(header::CONTENT_DISPOSITION, val);
        }
    }
    Ok(resp)
}

async fn get_lesson_summary(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
    Path(stem): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    validate_safe_segment(&stem)?;
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    let dirs = state
        .cfg
        .ensure_user_dirs(&user.username)
        .map_err(internal_err)?;
    let md_path = dirs.resumos_md.join(format!("{stem}.md"));
    if !md_path.is_file() {
        return Err((StatusCode::NOT_FOUND, "resumo não encontrado".to_string()));
    }
    let md = tokio::fs::read_to_string(&md_path)
        .await
        .map_err(internal_err)?;
    let mut resp = Response::new(Body::from(md));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/markdown; charset=utf-8"),
    );
    Ok(resp)
}

async fn post_lesson_summarize(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
    Path(stem): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    validate_safe_segment(&stem)?;
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    let path = summarize_lesson_on_disk(
        &state.cfg,
        &state.db,
        state.summarizer.as_ref(),
        &user.username,
        &stem,
    )
    .await
    .map_err(internal_str_err)?;
    Ok(Json(serde_json::json!({
        "generated": path.is_some(),
        "stem": stem
    })))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn post_internal_ingest(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<InternalIngestReq>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    let expected = state
        .cfg
        .internal_api_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or((
            StatusCode::UNAUTHORIZED,
            "token interno não configurado".to_string(),
        ))?;

    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.strip_prefix("Bearer "))
        .map(str::trim)
        .ok_or((
            StatusCode::UNAUTHORIZED,
            "Authorization Bearer obrigatório".to_string(),
        ))?;

    if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
        return Err((
            StatusCode::UNAUTHORIZED,
            "token interno inválido".to_string(),
        ));
    }

    let valid_user = Username::parse(&body.user_id)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("user_id inválido: {e}")))?;
    let sha_clean = body.sha256.trim();
    if sha_clean.is_empty()
        || !sha_clean
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err((StatusCode::BAD_REQUEST, "sha256 inválido".to_string()));
    }
    let fname_clean = body.filename.trim();
    validate_safe_segment(fname_clean)?;
    if !is_supported_audio_filename(fname_clean) {
        return Err((
            StatusCode::BAD_REQUEST,
            "extensão de áudio não suportada".to_string(),
        ));
    }

    state
        .db
        .ensure_user(
            valid_user.as_str(),
            None,
            None,
            &state.cfg.default_speaker_label,
        )
        .map_err(internal_err)?;
    state
        .cfg
        .ensure_user_dirs(valid_user.as_str())
        .map_err(internal_err)?;
    let job_id = state
        .db
        .enqueue_mocambo_job(valid_user.as_str(), fname_clean, sha_clean)
        .map_err(internal_err)?;
    state.queue_notify.notify_one();

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "accepted": true,
            "job_id": job_id,
            "file_id": body.file_id,
            "user_id": valid_user.as_str(),
            "filename": fname_clean,
            "sha256": sha_clean
        })),
    ))
}

async fn stream_audio(
    State(state): State<ApiState>,
    Path(filename): Path<String>,
    req: Request<Body>,
) -> Result<Response, (StatusCode, String)> {
    validate_safe_segment(&filename)?;
    let peer_ip = peer_ip_from_headers_or_ext(&req);
    let user = authenticate_request(&state, peer_ip, req.headers())?;

    if let Some(lesson) = state
        .db
        .get_lesson_by_audio_filename(&user.username, &filename)
        .map_err(internal_err)?
    {
        if let Some(sha) = lesson.mocambo_sha256 {
            return proxy_mocambo_audio(&state, &user, &sha, req.headers()).await;
        }
    }

    let dirs = state
        .cfg
        .ensure_user_dirs(&user.username)
        .map_err(internal_err)?;
    let audio_path = dirs.acervo_audios.join(&filename);
    if !audio_path.is_file() {
        return Err((StatusCode::NOT_FOUND, "áudio não encontrado".to_string()));
    }
    let resp = ServeFile::new(&audio_path)
        .oneshot(req)
        .await
        .map_err(internal_err)?;
    Ok(resp.into_response())
}

async fn proxy_mocambo_audio(
    state: &ApiState,
    user: &AuthenticatedUser,
    sha256: &str,
    headers: &HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let base_url = state.cfg.mocambo_url.as_deref().ok_or((
        StatusCode::BAD_GATEWAY,
        "GRALHA_MOCAMBO_URL não configurado para streaming remoto".to_string(),
    ))?;
    let token = state.cfg.internal_api_token.as_deref().ok_or((
        StatusCode::BAD_GATEWAY,
        "GRALHA_INTERNAL_API_TOKEN não configurado para streaming remoto".to_string(),
    ))?;

    let url = format!("{base_url}/api/internal/files/by-hash/{sha256}");
    let mut upstream = state
        .http_client
        .get(&url)
        .bearer_auth(token)
        .header("X-User", &user.username);
    if !user.groups.is_empty() {
        upstream = upstream.header("X-Groups", user.groups.join(","));
    }
    for h_name in [header::RANGE, header::IF_RANGE] {
        if let Some(val) = headers.get(&h_name) {
            upstream = upstream.header(&h_name, val);
        }
    }

    let resp = upstream.send().await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            format!("falha ao conectar ao Mocambo para streaming: {e}"),
        )
    })?;

    if resp.status() == StatusCode::NOT_FOUND {
        return Err((
            StatusCode::NOT_FOUND,
            "áudio original foi removido ou não está mais disponível no Mocambo".to_string(),
        ));
    }

    let status = resp.status();
    let mut out_headers = HeaderMap::new();
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(val) = resp.headers().get(&name) {
            out_headers.insert(name, val.clone());
        }
    }

    let body = Body::from_stream(resp.bytes_stream());
    let mut out = Response::new(body);
    *out.status_mut() = status;
    *out.headers_mut() = out_headers;
    Ok(out)
}

fn require_admin(user: &AuthenticatedUser) -> Result<(), (StatusCode, String)> {
    if !user.is_admin {
        return Err((
            StatusCode::FORBIDDEN,
            "acesso restrito a administradoras".to_string(),
        ));
    }
    Ok(())
}

async fn admin_logs(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
    Query(query): Query<LogsQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    require_admin(&user)?;
    let lines = state
        .log_buffer
        .tail(query.tail.unwrap_or(80).clamp(1, 500));
    Ok(Json(serde_json::json!({ "lines": lines })))
}

async fn admin_queue(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    require_admin(&user)?;
    let jobs = state.db.list_jobs().map_err(internal_err)?;
    Ok(Json(serde_json::to_value(jobs).map_err(internal_err)?))
}

async fn admin_health(
    State(state): State<ApiState>,
    peer_ip: PeerIp,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let user = auth_from_parts(&state, peer_ip, &headers)?;
    require_admin(&user)?;
    let models_dir = state.cfg.models_dir();
    let whisper_exists = models_dir
        .join("whisper")
        .join(state.cfg.whisper_variant.filename())
        .exists();
    Ok(Json(serde_json::json!({
        "status": "ok",
        "version": VERSION_FULL.trim(),
        "ollama_url": state.cfg.ollama_url,
        "ollama_model": state.cfg.ollama_model,
        "ldap_configured": state.cfg.auth.ldap_url.is_some(),
        "whisper_model_present": whisper_exists
    })))
}

fn validate_safe_segment(raw: &str) -> Result<(), (StatusCode, String)> {
    if raw.is_empty() || raw.contains('/') || raw.contains('\\') || raw.contains("..") {
        return Err((
            StatusCode::BAD_REQUEST,
            "identificador de arquivo inválido".to_string(),
        ));
    }
    Ok(())
}

fn internal_err(err: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

fn internal_str_err(err: String) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err)
}
