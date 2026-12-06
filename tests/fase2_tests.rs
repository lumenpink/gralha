use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use base64::Engine as _;
use gralha::domain::chunking::AudioChunk;
use gralha::domain::job::JobStatus;
use gralha::domain::ports::{BoxFuture, LdapAuthenticator};
use gralha::infra::auth::{escape_ldap_filter, extract_web_user, parse_basic_auth, CachedLdapAuth};
use gralha::infra::config::AppConfig;
use gralha::infra::db::Database;
use gralha::pipeline::watcher::{quarantine_file, scan_entradas_into_queue};
use gralha::web::webdav::webdav_router;
use http_body_util::BodyExt;
use tempfile::TempDir;
use tokio::sync::Notify;
use tower::ServiceExt;

struct CountingFakeLdap {
    calls: AtomicUsize,
}

impl CountingFakeLdap {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

impl LdapAuthenticator for CountingFakeLdap {
    fn authenticate<'a>(
        &'a self,
        login: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match (login, password) {
                ("alice" | "alice@escola.br", "segredo-alice") => Ok(Some("alice".to_string())),
                ("bob", "segredo-bob") => Ok(Some("bob".to_string())),
                _ => Ok(None),
            }
        })
    }
}

#[test]
fn db_isolates_users_lessons_chunks_and_recovers_jobs() {
    let tmp = TempDir::new().expect("tempdir");
    let db = Database::open(tmp.path().join("gralha.sqlite")).expect("open db");

    db.ensure_user("alice", Some("Alice"), Some("alice@x"), "Professora")
        .expect("alice");
    db.ensure_user("bob", Some("Bob"), Some("bob@x"), "Docente")
        .expect("bob");

    db.update_speaker_label("alice", "Educadora")
        .expect("update label");
    assert_eq!(
        db.get_user("alice")
            .expect("get")
            .expect("exists")
            .dominant_speaker_label,
        "Educadora"
    );

    db.upsert_lesson("alice", "aula1", "aula1.m4a", Some(120.0), false)
        .expect("lesson alice");
    db.upsert_lesson("bob", "aula_bob", "aula_bob.m4a", Some(60.0), true)
        .expect("lesson bob");

    assert_eq!(db.list_lessons_for_user("alice").expect("list").len(), 1);
    assert_eq!(
        db.list_lessons_for_user("alice").expect("list")[0].stem,
        "aula1"
    );

    let chunk_alice = AudioChunk {
        id: "aula1.m4a__chunk_0".to_string(),
        arquivo_audio: "aula1.m4a".to_string(),
        inicio_seg: 0.0,
        fim_seg: 10.0,
        falante_principal: "Educadora".to_string(),
        texto: "História da arte".to_string(),
    };
    let chunk_bob = AudioChunk {
        id: "aula_bob.m4a__chunk_0".to_string(),
        arquivo_audio: "aula_bob.m4a".to_string(),
        inicio_seg: 0.0,
        fim_seg: 10.0,
        falante_principal: "Docente".to_string(),
        texto: "Segredo do Bob".to_string(),
    };
    db.upsert_chunks("alice", &[(chunk_alice, vec![1.0, 0.0])])
        .expect("upsert alice");
    db.upsert_chunks("bob", &[(chunk_bob, vec![1.0, 0.0])])
        .expect("upsert bob");

    let hits = db
        .search_chunks_for_user("alice", &[1.0, 0.0], 5)
        .expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].arquivo_audio, "aula1.m4a");

    // Job queue recovery + 3-failure quarantine
    let job_id = db.enqueue_job("alice", "nova.m4a").expect("enqueue");
    assert_eq!(
        db.enqueue_job("alice", "nova.m4a").expect("idempotent"),
        job_id
    );

    let claimed = db.claim_next_job().expect("claim").expect("one job");
    assert_eq!(claimed.status, JobStatus::Processing);

    let recovered = db.recover_interrupted_jobs().expect("recover");
    assert_eq!(recovered, 1);

    let _ = db.claim_next_job().expect("claim1");
    assert_eq!(
        db.record_job_failure(job_id, "err1").expect("f1"),
        JobStatus::Pending
    );
    let _ = db.claim_next_job().expect("claim2");
    assert_eq!(
        db.record_job_failure(job_id, "err2").expect("f2"),
        JobStatus::Pending
    );
    let _ = db.claim_next_job().expect("claim3");
    assert_eq!(
        db.record_job_failure(job_id, "err3").expect("f3"),
        JobStatus::Quarantined
    );
}

#[test]
fn auth_blocks_spoofed_remote_user_from_untrusted_ip() {
    let cfg = AppConfig::default();
    let mut headers = HeaderMap::new();
    headers.insert("Remote-User", HeaderValue::from_static("alice"));
    headers.insert("Remote-Groups", HeaderValue::from_static("admins,users"));

    let untrusted: IpAddr = "203.0.113.10".parse().expect("ip");
    assert!(extract_web_user(&cfg.auth, untrusted, &headers).is_err());

    let trusted: IpAddr = "127.0.0.1".parse().expect("ip");
    let user = extract_web_user(&cfg.auth, trusted, &headers).expect("valid proxy");
    assert_eq!(user.username, "alice");
    assert!(user.is_admin);
}

#[test]
fn ldap_filter_escapes_special_characters_and_parses_basic_auth() {
    assert_eq!(escape_ldap_filter("a*(b)\\c\0"), "a\\2a\\28b\\29\\5cc\\00");
    let encoded = base64::engine::general_purpose::STANDARD.encode("alice:p@ss:1");
    let creds = parse_basic_auth(&format!("Basic {encoded}")).expect("basic");
    assert_eq!(creds, ("alice".to_string(), "p@ss:1".to_string()));
}

#[tokio::test]
async fn ldap_cache_avoids_repeated_binds_within_ttl() {
    let fake = Arc::new(CountingFakeLdap::new());
    let cached = CachedLdapAuth::new(fake.clone(), Duration::from_secs(60));

    let u1 = cached
        .authenticate("alice@escola.br", "segredo-alice")
        .await
        .expect("auth1");
    let u2 = cached
        .authenticate("alice@escola.br", "segredo-alice")
        .await
        .expect("auth2");
    assert_eq!(u1.as_deref(), Some("alice"));
    assert_eq!(u2.as_deref(), Some("alice"));
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn webdav_isolates_entrada_per_user_and_enqueues_valid_audio_on_put() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = AppConfig::with_base_dir(tmp.path());
    cfg.ensure_base_dirs().expect("base dirs");
    let db = Arc::new(Database::open(cfg.database_path()).expect("db"));
    let ldap = Arc::new(CachedLdapAuth::new(
        Arc::new(CountingFakeLdap::new()),
        Duration::from_secs(60),
    ));
    let notify = Arc::new(Notify::new());

    let app = webdav_router(Arc::new(cfg.clone()), db.clone(), ldap, notify);

    let alice_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("alice:segredo-alice")
    );
    let bob_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("bob:segredo-bob")
    );

    // 1. Unauthenticated request rejected with 401 + Basic challenge
    let unauth_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::from_bytes(b"PROPFIND").unwrap())
                .uri("/dav/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Alice uploads desktop.ini (should succeed on WebDAV, NOT enter job queue)
    let ini_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/dav/desktop.ini")
                .header(header::AUTHORIZATION, &alice_auth)
                .body(Body::from("junk"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(ini_resp.status().is_success());
    assert!(db.list_jobs().expect("jobs").is_empty());

    // 3. Alice uploads a valid audio file -> must enter job queue
    let put_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/dav/aula01.m4a")
                .header(header::AUTHORIZATION, &alice_auth)
                .body(Body::from(vec![1u8, 2, 3, 4]))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(put_resp.status().is_success());
    let jobs = db.list_jobs().expect("jobs");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].user_id, "alice");
    assert_eq!(jobs[0].filename, "aula01.m4a");

    // 4. Bob cannot see Alice's file in /dav/
    let bob_get = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/dav/aula01.m4a")
                .header(header::AUTHORIZATION, &bob_auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bob_get.status(), StatusCode::NOT_FOUND);
    let _ = bob_get.into_body().collect().await;

    // 5. Trusted proxy Remote-User works directly on WebDAV (Authelia forward_auth)
    let proxy_put = app
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/dav/via_proxy.m4a")
                .header("Remote-User", "alice")
                .body(Body::from(vec![9u8, 8, 7, 6]))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(proxy_put.status().is_success());
    let jobs = db.list_jobs().expect("jobs");
    assert!(jobs
        .iter()
        .any(|j| j.user_id == "alice" && j.filename == "via_proxy.m4a"));
}

#[test]
fn watcher_scans_user_entradas_and_quarantines_failed_audio() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = AppConfig::with_base_dir(tmp.path());
    cfg.ensure_base_dirs().expect("base");
    let user_dirs = cfg.ensure_user_dirs("carol").expect("carol");
    let db = Database::open(cfg.database_path()).expect("db");

    let audio_path = user_dirs.entrada.join("aula.mp3");
    std::fs::write(&audio_path, b"fake-mp3").expect("write audio");
    std::fs::write(user_dirs.entrada.join(".DS_Store"), b"junk").expect("write junk");

    let added = scan_entradas_into_queue(&cfg, &db).expect("scan");
    assert_eq!(added, 1);

    let quarantined =
        quarantine_file(&audio_path, &user_dirs.entrada_erro, "ffmpeg falhou").expect("quarantine");
    assert!(!audio_path.exists());
    assert!(quarantined.exists());
    let err_txt = quarantined.with_file_name(format!(
        "{}.erro.txt",
        quarantined.file_name().unwrap().to_string_lossy()
    ));
    assert!(err_txt.exists());
}
