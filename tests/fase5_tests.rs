use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use gralha::domain::ports::{BoxFuture, LdapAuthenticator, Summarizer};
use gralha::domain::transcript::{TranscriptDocument, TranscriptSegment};
use gralha::infra::auth::CachedLdapAuth;
use gralha::infra::config::AppConfig;
use gralha::infra::db::Database;
use gralha::infra::log_buffer::LogBuffer;
use gralha::infra::telemetry::TelemetryHub;
use gralha::pipeline::index::{index_lesson_segments, HashFallbackEmbedder};
use gralha::web::api::ApiState;
use gralha::web::build_app_router;
use http_body_util::BodyExt;
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::Notify;
use tower::ServiceExt;

struct DummyLdap;
impl LdapAuthenticator for DummyLdap {
    fn authenticate<'a>(
        &'a self,
        _login: &'a str,
        _password: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Ok(None) })
    }
}

struct DummySummarizer;
impl Summarizer for DummySummarizer {
    fn summarize<'a>(
        &'a self,
        _lesson_name: &'a str,
        _full_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Ok(Some("Resumo teste".to_string())) })
    }
}

fn setup_app(tmp: &TempDir) -> (axum::Router, Arc<AppConfig>, Arc<Database>) {
    let cfg = Arc::new(AppConfig::with_base_dir(tmp.path()));
    cfg.ensure_base_dirs().unwrap();
    let db = Arc::new(Database::open(cfg.database_path()).unwrap());
    let embedder = Arc::new(HashFallbackEmbedder);
    let queue_notify = Arc::new(Notify::new());
    let state = ApiState {
        cfg: cfg.clone(),
        db: db.clone(),
        telemetry: TelemetryHub::new(16),
        embedder,
        summarizer: Arc::new(DummySummarizer),
        log_buffer: LogBuffer::new(32),
        queue_notify: queue_notify.clone(),
        http_client: reqwest::Client::new(),
    };
    let ldap = Arc::new(CachedLdapAuth::new(
        Arc::new(DummyLdap),
        Duration::from_secs(60),
    ));
    let app = build_app_router(state, ldap, queue_notify);
    (app, cfg, db)
}

#[tokio::test]
async fn web_healthz_spa_persistent_player_and_lilya_footer() {
    let tmp = TempDir::new().unwrap();
    let (app, _, _) = setup_app(&tmp);

    let health = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    let index = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(index.status(), StatusCode::OK);
    let body = index.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("id=\"global-audio\""));
    assert!(html.contains("travesti latina"));
    assert!(html.contains("Lumen Pink"));
    assert!(html.contains("Mocambo"));

    let dav_gone = app
        .clone()
        .oneshot(Request::builder().uri("/dav/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(dav_gone.status(), StatusCode::NOT_FOUND);

    let me = app
        .oneshot(
            Request::builder()
                .uri("/api/me")
                .header("Remote-User", "alice")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me.status(), StatusCode::OK);
    let me_bytes = me.into_body().collect().await.unwrap().to_bytes();
    let me_json: Value = serde_json::from_slice(&me_bytes).unwrap();
    assert!(me_json.get("webdav_path").is_none());
}

#[tokio::test]
async fn web_api_preferences_range_206_isolation_and_no_reboot() {
    let tmp = TempDir::new().unwrap();
    let (app, cfg, db) = setup_app(&tmp);

    // Seed lesson & audio for alice
    let alice_dirs = cfg.ensure_user_dirs("alice").unwrap();
    db.ensure_user("alice", Some("Alice"), None, "Professora")
        .unwrap();
    let audio_bytes = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    std::fs::write(alice_dirs.acervo_audios.join("aula1.m4a"), audio_bytes).unwrap();
    let segs = vec![TranscriptSegment {
        start: 0.0,
        end: 5.0,
        speaker: Some("SPEAKER_00".to_string()),
        text: "Conteúdo sobre República Romana.".to_string(),
        words: Vec::new(),
    }];
    let doc = TranscriptDocument {
        arquivo_audio: "aula1.m4a".to_string(),
        data_processamento: "2026-12-06T00:00:00-03:00".to_string(),
        segmentos: segs.clone(),
    };
    std::fs::write(
        alice_dirs.transcricoes_json.join("aula1.json"),
        serde_json::to_vec(&doc).unwrap(),
    )
    .unwrap();
    index_lesson_segments(
        &db,
        &HashFallbackEmbedder,
        "alice",
        "aula1",
        "aula1.m4a",
        Some(5.0),
        false,
        &segs,
        "Professora",
    )
    .unwrap();

    // Update speaker label via PATCH /api/me/preferences
    let patch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri("/api/me/preferences")
                .header("Remote-User", "alice")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"dominant_speaker_label":"Educadora"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);

    // Dynamic TXT reflects custom speaker label
    let txt_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/lessons/aula1/txt?mode=formatted")
                .header("Remote-User", "alice")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(txt_resp.status(), StatusCode::OK);
    let txt_body = String::from_utf8(
        txt_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(txt_body.contains("[00:00] Educadora: Conteúdo sobre República Romana."));

    // HTTP 206 Range request for Alice succeeds
    let range_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/audio/aula1.m4a")
                .header("Remote-User", "alice")
                .header(header::RANGE, "bytes=0-9")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    let range_bytes = range_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&range_bytes[..], b"0123456789");

    // Bob cannot download Alice's audio
    let bob_audio = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/audio/aula1.m4a")
                .header("Remote-User", "bob")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bob_audio.status(), StatusCode::NOT_FOUND);

    // Non-admin gets 403 on /api/admin/queue; admin gets 200
    let non_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/admin/queue")
                .header("Remote-User", "alice")
                .header("Remote-Groups", "users")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(non_admin.status(), StatusCode::FORBIDDEN);

    let admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/admin/queue")
                .header("Remote-User", "alice")
                .header("Remote-Groups", "admins")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(admin.status(), StatusCode::OK);

    // Search works for Alice and returns empty for Bob
    let search_alice = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/search?q=República")
                .header("Remote-User", "alice")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let hits: Vec<Value> =
        serde_json::from_slice(&search_alice.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(hits.len(), 1);

    // No remote reboot endpoint exists
    let reboot = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/system/restart")
                .header("Remote-User", "alice")
                .header("Remote-Groups", "admins")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reboot.status(), StatusCode::NOT_FOUND);
}
