use std::net::IpAddr;

use axum::http::{HeaderMap, HeaderValue};
use gralha::domain::chunking::AudioChunk;
use gralha::domain::job::JobStatus;
use gralha::infra::auth::extract_web_user;
use gralha::infra::config::AppConfig;
use gralha::infra::db::Database;
use gralha::pipeline::watcher::{quarantine_file, scan_entradas_into_queue};
use tempfile::TempDir;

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

fn read_proc_syscr() -> u64 {
    let content = std::fs::read_to_string("/proc/self/io").expect("/proc/self/io");
    content
        .lines()
        .find_map(|line| {
            line.strip_prefix("syscr:")
                .map(|v| v.trim().parse::<u64>().unwrap())
        })
        .expect("syscr presente em /proc/self/io")
}

#[test]
fn watcher_does_not_self_trigger_inotify_loop_during_idle_scan() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = std::sync::Arc::new(AppConfig::with_base_dir(tmp.path()));
    cfg.ensure_base_dirs().expect("base");
    cfg.ensure_user_dirs("alice").expect("alice");
    let db = std::sync::Arc::new(Database::open(cfg.database_path()).expect("db"));
    let notify = std::sync::Arc::new(tokio::sync::Notify::new());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let handle = rt.spawn({
        let cfg = std::sync::Arc::clone(&cfg);
        let db = std::sync::Arc::clone(&db);
        let notify = std::sync::Arc::clone(&notify);
        async move {
            let h = gralha::pipeline::watcher::spawn_entrada_watcher(cfg, db, notify);
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            h.abort();
        }
    });

    let before = read_proc_syscr();
    rt.block_on(handle).expect("runtime");
    let after = read_proc_syscr();
    let delta = after.saturating_sub(before);

    assert!(
        delta < 500,
        "watcher entrou em loop de scan ocioso: delta syscr={delta} em 300ms"
    );
}

#[test]
fn should_trigger_scan_accepts_only_content_mutations() {
    use gralha::pipeline::watcher::should_trigger_scan;
    use notify::event::{AccessKind, CreateKind, DataChange, ModifyKind, RemoveKind};
    use notify::EventKind;

    assert!(should_trigger_scan(&EventKind::Create(CreateKind::File)));
    assert!(should_trigger_scan(&EventKind::Modify(ModifyKind::Data(
        DataChange::Any
    ))));
    assert!(should_trigger_scan(&EventKind::Remove(RemoveKind::File)));
    assert!(!should_trigger_scan(&EventKind::Access(AccessKind::Any)));
    assert!(!should_trigger_scan(&EventKind::Other));
    assert!(!should_trigger_scan(&EventKind::Any));
}
