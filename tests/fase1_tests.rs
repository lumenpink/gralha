use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gralha::domain::user::{UserPreferences, Username};
use gralha::infra::config::{AppConfig, WhisperVariant};
use gralha::infra::downloader::{
    default_model_specs, download_resilient, DownloadOptions, DownloadSpec,
};
use gralha::infra::telemetry::{TelemetryEvent, TelemetryHub};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn config_creates_base_and_isolated_user_dirs() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = AppConfig::with_base_dir(tmp.path());
    cfg.ensure_base_dirs().expect("base dirs");

    assert!(tmp.path().join("data/users").is_dir());
    assert!(tmp.path().join("models/whisper").is_dir());
    assert!(tmp.path().join("models/diarization").is_dir());
    assert!(tmp.path().join("models/embeddings").is_dir());
    assert!(tmp.path().join("logs").is_dir());

    let user_dirs = cfg.ensure_user_dirs("maria.silva").expect("user dirs");
    assert!(user_dirs.entrada.is_dir());
    assert!(user_dirs.entrada_erro.is_dir());
    assert!(user_dirs.acervo_audios.is_dir());
    assert!(user_dirs.transcricoes_json.is_dir());
    assert!(user_dirs.transcricoes_txt.is_dir());
    assert!(user_dirs.resumos_md.is_dir());
}

#[test]
fn config_rejects_path_traversal_usernames() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = AppConfig::with_base_dir(tmp.path());
    assert!(cfg.ensure_user_dirs("../etc").is_err());
    assert!(cfg.ensure_user_dirs("a/b").is_err());
    assert!(cfg.ensure_user_dirs("").is_err());
    assert!(Username::parse("lumen").is_ok());
    assert!(UserPreferences::with_speaker_label("Docente").is_ok());
    assert!(UserPreferences::with_speaker_label("   ").is_err());
}

#[test]
fn telemetry_filters_events_per_user() {
    let hub = TelemetryHub::new(16);
    let alice_event = TelemetryEvent::Processing {
        user_id: "alice".to_string(),
        filename: "aula1.m4a".to_string(),
        stage: "Transcrevendo".to_string(),
        pct: 45,
    };
    let dl_event = TelemetryEvent::Downloading {
        model: "whisper".to_string(),
        downloaded_bytes: 100,
        total_bytes: Some(200),
        pct: 50,
    };

    assert!(hub.is_visible_to(&alice_event, "alice"));
    assert!(!hub.is_visible_to(&alice_event, "bob"));
    assert!(hub.is_visible_to(&dl_event, "bob"));
}

#[test]
fn default_model_specs_include_whisper_vad_diarization_and_embeddings() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = AppConfig::with_base_dir(tmp.path());
    assert_eq!(cfg.whisper_variant, WhisperVariant::Q8_0);
    assert_eq!(cfg.whisper_beam_size, 3);

    let specs = default_model_specs(tmp.path(), WhisperVariant::Q8_0);
    assert!(specs.len() >= 5);
    assert!(specs
        .iter()
        .any(|s| s.dest_path.ends_with("ggml-large-v3-turbo-q8_0.bin")));
    assert!(specs
        .iter()
        .any(|s| s.dest_path.ends_with("ggml-silero-v5.1.2.bin")));
}

#[tokio::test]
async fn downloader_resumes_from_partial_file_and_writes_verified_manifest() {
    let payload = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ".repeat(64);
    let expected_sha = hex::encode(Sha256::digest(&payload));

    let tmp = TempDir::new().expect("tempdir");
    let dest = tmp.path().join("model.bin");
    let part = tmp.path().join("model.bin.part");
    std::fs::write(&part, &payload[..500]).expect("write .part");

    let requests = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let payload_srv = payload.clone();
    let req_srv = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            req_srv.fetch_add(1, Ordering::SeqCst);

            let start = req
                .lines()
                .find_map(|l| {
                    let lower = l.to_ascii_lowercase();
                    lower
                        .strip_prefix("range: bytes=")
                        .and_then(|r| r.strip_suffix('-'))
                        .and_then(|num| num.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);

            let slice = &payload_srv[start..];
            let header = if start > 0 {
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    slice.len(),
                    start,
                    payload_srv.len() - 1,
                    payload_srv.len()
                )
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                )
            };
            let _ = sock.write_all(header.as_bytes()).await;
            let _ = sock.write_all(slice).await;
        }
    });

    let spec = DownloadSpec {
        name: "test-model".to_string(),
        url: format!("http://{addr}/model.bin"),
        dest_path: dest.clone(),
        expected_sha256: Some(expected_sha.clone()),
    };
    let opts = DownloadOptions {
        stall_timeout: Duration::from_secs(5),
        min_speed_bytes_per_sec: 1,
        max_retries: 3,
        retry_delay: Duration::from_millis(50),
    };

    let out = download_resilient(&spec, &opts, None)
        .await
        .expect("download should succeed");
    assert_eq!(out, dest);
    assert_eq!(std::fs::read(&dest).expect("read dest"), payload);
    assert!(!part.exists(), ".part must be promoted atomically");
    assert!(tmp.path().join("model.bin.verified.json").exists());
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    download_resilient(&spec, &opts, None)
        .await
        .expect("fast-path should succeed");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn downloader_recovers_from_http_416_oversized_part() {
    let payload = b"small-valid-payload".to_vec();
    let expected_sha = hex::encode(Sha256::digest(&payload));

    let tmp = TempDir::new().expect("tempdir");
    let dest = tmp.path().join("small.bin");
    let part = tmp.path().join("small.bin.part");
    std::fs::write(&part, vec![b'x'; 1024]).expect("oversized .part");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let payload_srv = payload.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let has_range = req.to_ascii_lowercase().contains("range: bytes=");

            if has_range {
                let resp = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
            } else {
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_srv.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&payload_srv).await;
            }
        }
    });

    let spec = DownloadSpec {
        name: "small-model".to_string(),
        url: format!("http://{addr}/small.bin"),
        dest_path: dest.clone(),
        expected_sha256: Some(expected_sha),
    };
    let opts = DownloadOptions {
        stall_timeout: Duration::from_secs(5),
        min_speed_bytes_per_sec: 1,
        max_retries: 3,
        retry_delay: Duration::from_millis(20),
    };

    download_resilient(&spec, &opts, None)
        .await
        .expect("should recover from 416");
    assert_eq!(std::fs::read(&dest).expect("read dest"), payload);
}
