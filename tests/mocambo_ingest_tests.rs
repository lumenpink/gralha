use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use gralha::domain::ports::{
    BoxFuture, Diarizer, Embedder, LdapAuthenticator, ProgressCallback, Summarizer, Transcriber,
};
use gralha::domain::transcript::{SpeakerTurn, TranscriptSegment};
use gralha::infra::auth::CachedLdapAuth;
use gralha::infra::config::AppConfig;
use gralha::infra::db::Database;
use gralha::infra::log_buffer::LogBuffer;
use gralha::infra::telemetry::TelemetryHub;
use gralha::pipeline::{PipelineEngines, PipelineWorker};
use gralha::web::api::ApiState;
use gralha::web::build_app_router;
use http_body_util::BodyExt;
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::Notify;
use tower::ServiceExt;

fn build_wav_bytes(seconds: u32) -> Vec<u8> {
    let sample_rate = 16_000u32;
    let num_samples = sample_rate * seconds;
    let data_bytes = num_samples * 2;
    let riff_size = 36 + data_bytes;

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    buf.resize(44 + data_bytes as usize, 0x2A);
    buf
}

type MockFileMap = Arc<Mutex<HashMap<String, (String, Vec<u8>)>>>;

#[derive(Clone)]
struct MockMocamboState {
    expected_token: String,
    files: MockFileMap,
    seen_groups: Arc<Mutex<Vec<Option<String>>>>,
}

async fn mock_by_hash(
    State(st): State<MockMocamboState>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
) -> Response {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    if auth != Some(st.expected_token.as_str()) {
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .body(Body::from("unauthorized"))
            .unwrap();
    }
    let Some(user) = headers.get("x-user").and_then(|v| v.to_str().ok()) else {
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(Body::from("missing X-User"))
            .unwrap();
    };
    let groups = headers
        .get("x-groups")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    st.seen_groups.lock().unwrap().push(groups);

    let guard = st.files.lock().unwrap();
    let Some((owner, data)) = guard.get(&sha256) else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from("not found"))
            .unwrap();
    };
    if owner != user {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from("forbidden/not found"))
            .unwrap();
    }

    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(spec) = range_hdr.strip_prefix("bytes=") {
            let mut parts = spec.split('-');
            let start: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let end_req: usize = parts
                .next()
                .and_then(|s| if s.is_empty() { None } else { s.parse().ok() })
                .unwrap_or_else(|| data.len().saturating_sub(1));
            let end = end_req.min(data.len().saturating_sub(1));
            if start <= end && start < data.len() {
                let slice = data[start..=end].to_vec();
                return Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, "audio/wav")
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{}", data.len()),
                    )
                    .header(header::CONTENT_LENGTH, slice.len().to_string())
                    .body(Body::from(slice))
                    .unwrap();
            }
        }
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "audio/wav")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, data.len().to_string())
        .body(Body::from(data.clone()))
        .unwrap()
}

async fn spawn_mock_mocambo(
    token: &str,
    files: HashMap<String, (String, Vec<u8>)>,
) -> (String, MockMocamboState) {
    let state = MockMocamboState {
        expected_token: token.to_string(),
        files: Arc::new(Mutex::new(files)),
        seen_groups: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/api/internal/files/by-hash/{sha256}", get(mock_by_hash))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state)
}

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

struct FakeTranscriber;
impl Transcriber for FakeTranscriber {
    fn transcribe(
        &self,
        samples_16k: &[f32],
        on_progress: ProgressCallback,
    ) -> Result<Vec<TranscriptSegment>, String> {
        assert!(!samples_16k.is_empty());
        on_progress(100);
        Ok(vec![TranscriptSegment {
            start: 0.0,
            end: 1.0,
            speaker: None,
            text: "Aula via Mocambo funcionando.".to_string(),
            words: Vec::new(),
        }])
    }
}

struct FakeDiarizer;
impl Diarizer for FakeDiarizer {
    fn diarize(
        &self,
        _samples_16k: &[f32],
        on_progress: ProgressCallback,
    ) -> Result<Vec<SpeakerTurn>, String> {
        on_progress(100);
        Ok(vec![SpeakerTurn {
            start: 0.0,
            end: 1.0,
            speaker: "SPEAKER_00".to_string(),
        }])
    }
}

struct FakeEmbedder;
impl Embedder for FakeEmbedder {
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        Ok(texts.iter().map(|_| vec![1.0; 384]).collect())
    }
}

struct FakeSummarizer;
impl Summarizer for FakeSummarizer {
    fn summarize<'a>(
        &'a self,
        _lesson_name: &'a str,
        _full_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Ok(Some("Resumo Mocambo".to_string())) })
    }
}

fn setup_gralha(
    tmp: &TempDir,
    mocambo_url: Option<String>,
    token: Option<String>,
) -> (axum::Router, Arc<AppConfig>, Arc<Database>, Arc<Notify>) {
    let mut cfg = AppConfig::with_base_dir(tmp.path());
    cfg.mocambo_url = mocambo_url;
    cfg.internal_api_token = token;
    cfg.ensure_base_dirs().unwrap();
    let cfg = Arc::new(cfg);
    let db = Arc::new(Database::open(cfg.database_path()).unwrap());
    let queue_notify = Arc::new(Notify::new());
    let state = ApiState {
        cfg: cfg.clone(),
        db: db.clone(),
        telemetry: TelemetryHub::new(32),
        embedder: Arc::new(FakeEmbedder),
        summarizer: Arc::new(FakeSummarizer),
        log_buffer: LogBuffer::new(32),
        queue_notify: queue_notify.clone(),
        http_client: reqwest::Client::new(),
    };
    let ldap = Arc::new(CachedLdapAuth::new(
        Arc::new(DummyLdap),
        Duration::from_secs(60),
    ));
    let app = build_app_router(state, ldap, queue_notify.clone());
    (app, cfg, db, queue_notify)
}

#[tokio::test]
async fn internal_ingest_validates_token_payload_and_enqueues_mocambo_job() {
    let tmp = TempDir::new().unwrap();
    let (app, _, db, _) = setup_gralha(
        &tmp,
        Some("http://127.0.0.1:9".into()),
        Some("segredo-123".into()),
    );

    let valid_body = serde_json::json!({
        "user_id": "natasha",
        "sha256": "deadbeef01",
        "file_id": 42,
        "filename": "aula_ref.wav"
    })
    .to_string();

    // Sem Bearer -> 401
    let r_unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/internal/ingest")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(valid_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);

    // Token errado -> 401
    let r_bad_tok = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/internal/ingest")
                .header(header::AUTHORIZATION, "Bearer errado")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(valid_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_bad_tok.status(), StatusCode::UNAUTHORIZED);

    // Extensão inválida -> 400
    let bad_ext = serde_json::json!({
        "user_id": "natasha",
        "sha256": "deadbeef01",
        "filename": "notas.txt"
    })
    .to_string();
    let r_bad_ext = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/internal/ingest")
                .header(header::AUTHORIZATION, "Bearer segredo-123")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(bad_ext))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_bad_ext.status(), StatusCode::BAD_REQUEST);

    // Válido -> 202 Accepted
    let r_ok = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/internal/ingest")
                .header(header::AUTHORIZATION, "Bearer segredo-123")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(valid_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_ok.status(), StatusCode::ACCEPTED);
    let jobs = db.list_jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].user_id, "natasha");
    assert_eq!(jobs[0].filename, "aula_ref.wav");
    assert_eq!(jobs[0].mocambo_sha256.as_deref(), Some("deadbeef01"));
}

#[tokio::test]
async fn worker_processes_mocambo_reference_without_duplicating_acervo_and_cleans_temp() {
    let wav = build_wav_bytes(1);
    let mut files = HashMap::new();
    files.insert("hash_aula_1".to_string(), ("natasha".to_string(), wav));
    let (mocambo_url, _mock_state) = spawn_mock_mocambo("tok-ok", files).await;

    let tmp = TempDir::new().unwrap();
    let (app, cfg, db, queue_notify) =
        setup_gralha(&tmp, Some(mocambo_url), Some("tok-ok".to_string()));

    let payload = serde_json::json!({
        "user_id": "natasha",
        "sha256": "hash_aula_1",
        "file_id": 7,
        "filename": "aula_ref.wav"
    })
    .to_string();
    let r_ok = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/internal/ingest")
                .header(header::AUTHORIZATION, "Bearer tok-ok")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_ok.status(), StatusCode::ACCEPTED);

    let worker = PipelineWorker::new(
        cfg.clone(),
        db.clone(),
        TelemetryHub::new(16),
        queue_notify,
        PipelineEngines {
            transcriber: Arc::new(FakeTranscriber),
            diarizer: Arc::new(FakeDiarizer),
            embedder: Arc::new(FakeEmbedder),
            summarizer: Arc::new(FakeSummarizer),
        },
        Duration::from_millis(10),
    );
    assert!(worker.process_next_once().await.unwrap());

    let dirs = cfg.ensure_user_dirs("natasha").unwrap();
    assert!(dirs.transcricoes_json.join("aula_ref.json").is_file());
    assert!(dirs.resumos_md.join("aula_ref.md").is_file());
    assert!(
        !dirs.acervo_audios.join("aula_ref.wav").exists(),
        "não deve duplicar áudio em acervo_audios/"
    );

    let lesson = db
        .get_lesson_by_audio_filename("natasha", "aula_ref.wav")
        .unwrap()
        .expect("lição gravada");
    assert_eq!(lesson.mocambo_sha256.as_deref(), Some("hash_aula_1"));

    // Nenhum diretório temporário residual em data/
    let data_entries: Vec<PathBuf> = std::fs::read_dir(cfg.base_dir.join("data"))
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with(".mocambo_tmp"))
                .unwrap_or(false)
        })
        .collect();
    assert!(
        data_entries.is_empty(),
        "diretório temporário deve ser removido: {data_entries:?}"
    );
}

#[tokio::test]
async fn audio_endpoint_proxies_range_206_from_mocambo_handles_404_and_keeps_local_fallback() {
    let wav = build_wav_bytes(1);
    let mut files = HashMap::new();
    files.insert(
        "hash_stream".to_string(),
        ("natasha".to_string(), wav.clone()),
    );
    let (mocambo_url, mock_state) = spawn_mock_mocambo("tok-stream", files).await;

    let tmp = TempDir::new().unwrap();
    let (app, cfg, db, _) = setup_gralha(&tmp, Some(mocambo_url), Some("tok-stream".to_string()));
    db.ensure_user("natasha", None, None, "Professora").unwrap();
    db.upsert_lesson_with_mocambo(
        "natasha",
        "remota",
        "remota.wav",
        Some(1.0),
        false,
        Some("hash_stream"),
    )
    .unwrap();
    db.upsert_lesson_with_mocambo(
        "natasha",
        "sumida",
        "sumida.wav",
        Some(1.0),
        false,
        Some("hash_inexistente"),
    )
    .unwrap();

    // 1. Proxy 206 Partial Content com repasse de Range e Remote-Groups -> X-Groups
    let resp_206 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/audio/remota.wav")
                .header("Remote-User", "natasha")
                .header("Remote-Groups", "alunas,turma_a")
                .header(header::RANGE, "bytes=0-31")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_206.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp_206
            .headers()
            .get(header::CONTENT_RANGE)
            .unwrap()
            .to_str()
            .unwrap(),
        format!("bytes 0-31/{}", wav.len())
    );
    let slice = resp_206.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(slice.as_ref(), &wav[0..32]);
    assert_eq!(
        mock_state.seen_groups.lock().unwrap()[0].as_deref(),
        Some("alunas,turma_a")
    );

    // 2. Mocambo retornando 404 -> resposta clara 404
    let resp_404 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/audio/sumida.wav")
                .header("Remote-User", "natasha")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_404.status(), StatusCode::NOT_FOUND);
    let err_txt = String::from_utf8(
        resp_404
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        err_txt.to_lowercase().contains("mocambo"),
        "esperada menção clara ao Mocambo em 404: {err_txt}"
    );

    // 3. Fallback local quando mocambo_sha256 é NULL
    let dirs = cfg.ensure_user_dirs("natasha").unwrap();
    std::fs::write(dirs.acervo_audios.join("local.wav"), &wav).unwrap();
    db.upsert_lesson("natasha", "local", "local.wav", Some(1.0), false)
        .unwrap();
    let resp_local = app
        .oneshot(
            Request::builder()
                .uri("/api/audio/local.wav")
                .header("Remote-User", "natasha")
                .header(header::RANGE, "bytes=0-15")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_local.status(), StatusCode::PARTIAL_CONTENT);
    let local_bytes = resp_local.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(local_bytes.as_ref(), &wav[0..16]);

    // Suprime aviso de Value caso não usado em futuras edições
    let _: Value = serde_json::json!({});
}
