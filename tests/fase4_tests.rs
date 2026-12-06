use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use gralha::domain::ports::Summarizer;
use gralha::domain::transcript::{TranscriptDocument, TranscriptSegment};
use gralha::infra::config::AppConfig;
use gralha::infra::db::Database;
use gralha::pipeline::index::{import_v1_archive, reindex_user_lessons, HashFallbackEmbedder};
use gralha::pipeline::summarize::{summarize_lesson_on_disk, OllamaSummarizer};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[derive(Clone)]
struct MockOllamaState {
    calls: Arc<AtomicUsize>,
    saw_keep_alive_zero: Arc<AtomicUsize>,
}

async fn mock_ollama_generate(
    State(state): State<MockOllamaState>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let idx = state.calls.fetch_add(1, Ordering::SeqCst) + 1;
    if body.get("keep_alive").and_then(Value::as_i64) == Some(0) {
        state.saw_keep_alive_zero.fetch_add(1, Ordering::SeqCst);
    }
    assert_eq!(
        body.get("options")
            .and_then(|o| o.get("num_ctx"))
            .and_then(Value::as_u64),
        Some(8192)
    );
    Json(json!({
        "response": format!("Resumo mock #{idx}")
    }))
}

#[tokio::test]
async fn ollama_summarizer_sends_keep_alive_zero_and_uses_map_reduce_for_long_lessons() {
    let state = MockOllamaState {
        calls: Arc::new(AtomicUsize::new(0)),
        saw_keep_alive_zero: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/api/generate", post(mock_ollama_generate))
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let summarizer =
        OllamaSummarizer::new(format!("http://{addr}"), "qwen2.5:3b".to_string(), 8192);

    // 1. Short lesson -> single call
    let short_out = summarizer
        .summarize("aula_curta", "Texto curto de exemplo.")
        .await
        .expect("short ok")
        .expect("some summary");
    assert!(short_out.contains("Resumo mock #1"));
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);

    // 2. Long lesson (> 20,000 chars) -> map-reduce (2 chunks + 1 final synthesis = 3 calls)
    let line = "Conceito pedagógico importante da aula.\n";
    let long_text = line.repeat(600); // ~24,600 chars
    let long_out = summarizer
        .summarize("aula_longa", &long_text)
        .await
        .expect("long ok")
        .expect("some summary");
    assert!(long_out.contains("Resumo mock #"));
    assert_eq!(state.calls.load(Ordering::SeqCst), 4);
    assert_eq!(state.saw_keep_alive_zero.load(Ordering::SeqCst), 4);

    // 3. Offline Ollama -> graceful Ok(None)
    let offline = OllamaSummarizer::new(
        "http://127.0.0.1:9".to_string(),
        "qwen2.5:3b".to_string(),
        8192,
    );
    let res = offline
        .summarize("aula_offline", "Texto")
        .await
        .expect("graceful");
    assert!(res.is_none());
}

#[tokio::test]
async fn reindex_and_import_v1_populate_isolated_user_library() {
    let tmp = TempDir::new().expect("tempdir");
    let v1_dir = tmp.path().join("v1_estacao");
    std::fs::create_dir_all(v1_dir.join("acervo_audios")).unwrap();
    std::fs::create_dir_all(v1_dir.join("transcricoes_json")).unwrap();
    std::fs::create_dir_all(v1_dir.join("transcricoes_txt")).unwrap();
    std::fs::create_dir_all(v1_dir.join("resumos_md")).unwrap();

    std::fs::write(v1_dir.join("acervo_audios/historia.m4a"), b"audio").unwrap();
    std::fs::write(v1_dir.join("transcricoes_txt/historia.txt"), "txt").unwrap();
    std::fs::write(v1_dir.join("resumos_md/historia.md"), "# Resumo: historia").unwrap();

    let doc = TranscriptDocument {
        arquivo_audio: "historia.m4a".to_string(),
        data_processamento: "2026-12-05T23:05:00-03:00".to_string(),
        segmentos: vec![TranscriptSegment {
            start: 0.0,
            end: 15.0,
            speaker: Some("SPEAKER_00".to_string()),
            text: "Revolução Francesa e iluminismo.".to_string(),
            words: Vec::new(),
        }],
    };
    std::fs::write(
        v1_dir.join("transcricoes_json/historia.json"),
        serde_json::to_vec_pretty(&doc).unwrap(),
    )
    .unwrap();

    let gralha_root = tmp.path().join("gralha_root");
    let cfg = AppConfig::with_base_dir(&gralha_root);
    cfg.ensure_base_dirs().unwrap();
    let db = Database::open(cfg.database_path()).unwrap();
    let embedder = HashFallbackEmbedder;

    let imported = import_v1_archive(&cfg, &db, &embedder, "alice", &v1_dir).expect("import");
    assert_eq!(imported, 1);

    let lessons = db.list_lessons_for_user("alice").unwrap();
    assert_eq!(lessons.len(), 1);
    assert!(lessons[0].has_summary);
    assert!(db.list_lessons_for_user("bob").unwrap().is_empty());

    let query_vec = embedder
        .embed_single("Revolução Francesa iluminismo")
        .unwrap();
    let hits = db.search_chunks_for_user("alice", &query_vec, 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].arquivo_audio, "historia.m4a");

    let reindexed = reindex_user_lessons(&cfg, &db, &embedder, "alice").expect("reindex");
    assert_eq!(reindexed, 1);

    // Test summarize_lesson_on_disk with mock server
    let state = MockOllamaState {
        calls: Arc::new(AtomicUsize::new(0)),
        saw_keep_alive_zero: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/api/generate", post(mock_ollama_generate))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let summarizer =
        OllamaSummarizer::new(format!("http://{addr}"), "qwen2.5:3b".to_string(), 8192);
    let md_path = summarize_lesson_on_disk(&cfg, &db, &summarizer, "alice", "historia")
        .await
        .expect("summarize on disk")
        .expect("md path");
    assert!(std::fs::read_to_string(md_path)
        .unwrap()
        .contains("# Resumo: historia"));
}
