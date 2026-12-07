use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Local;
use notify::{Event, EventKind, RecursiveMode, Watcher};
use tokio::sync::Notify;

use crate::domain::job::{is_supported_audio_filename, non_colliding_filename};
use crate::infra::config::{AppConfig, ConfigError};
use crate::infra::db::{Database, DbError};

/// Varre todas as pastas `data/users/*/entrada/` e enfileira áudios válidos não vazios.
pub fn scan_entradas_into_queue(cfg: &AppConfig, db: &Database) -> Result<usize, WatcherError> {
    let users_root = cfg.users_root_dir();
    if !users_root.exists() {
        return Ok(0);
    }

    let mut enqueued = 0usize;
    for entry in std::fs::read_dir(&users_root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let username = entry.file_name().to_string_lossy().to_string();
        let entrada = entry.path().join("entrada");
        if !entrada.is_dir() {
            continue;
        }

        let mut files: Vec<(std::time::SystemTime, String)> = Vec::new();
        for f in std::fs::read_dir(&entrada)? {
            let f = f?;
            let meta = f.metadata()?;
            if !meta.is_file() || meta.len() == 0 {
                continue;
            }
            let fname = f.file_name().to_string_lossy().to_string();
            if is_supported_audio_filename(&fname) {
                let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                files.push((mtime, fname));
            }
        }
        files.sort_by_key(|(mtime, _)| *mtime);

        if !files.is_empty() {
            db.ensure_user(&username, None, None, &cfg.default_speaker_label)?;
            for (_, fname) in files {
                db.enqueue_job(&username, &fname)?;
                enqueued += 1;
            }
        }
    }

    Ok(enqueued)
}

/// Aguarda estabilidade do tamanho do arquivo por 2 verificações para evitar leitura durante cópia.
pub async fn wait_until_file_stable(path: &Path, interval: Duration) -> bool {
    let mut prev_size: Option<u64> = None;
    for _ in 0..30 {
        let Ok(meta) = tokio::fs::metadata(path).await else {
            return false;
        };
        let size = meta.len();
        if size > 0 && prev_size == Some(size) && tokio::fs::File::open(path).await.is_ok() {
            return true;
        }
        prev_size = Some(size);
        tokio::time::sleep(interval).await;
    }
    false
}

/// Move áudio com falha definitiva para `entrada_erro/` gravando `<arquivo>.erro.txt`.
pub fn quarantine_file(
    audio_path: &Path,
    entrada_erro_dir: &Path,
    reason: &str,
) -> Result<PathBuf, std::io::Error> {
    std::fs::create_dir_all(entrada_erro_dir)?;
    let orig_name = audio_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "desconhecido.bin".to_string());
    let ts = Local::now().format("%Y%m%d_%H%M%S").to_string();
    let target_name = non_colliding_filename(&orig_name, &ts, |candidate| {
        entrada_erro_dir.join(candidate).exists()
    });
    let dest = entrada_erro_dir.join(&target_name);
    std::fs::rename(audio_path, &dest)?;

    let err_report = entrada_erro_dir.join(format!("{target_name}.erro.txt"));
    let body = format!(
        "Data: {}\nArquivo: {}\nErro:\n{}\n",
        Local::now().to_rfc3339(),
        orig_name,
        reason
    );
    std::fs::write(err_report, body)?;
    Ok(dest)
}

/// Retorna `true` apenas para eventos que alteram conteúdo em `entrada/`.
///
/// Eventos `Access` (como `IN_OPEN`/`IN_CLOSE_NOWRITE` gerados pelo `read_dir` de
/// `scan_entradas_into_queue`) DEVEM ser ignorados; caso contrário o próprio scan
/// re-acorda o watcher em loop contínuo (bug #9).
pub fn should_trigger_scan(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

/// Inicia watcher de sistema de arquivos (`notify`) + reconciliação periódica das pastas `entrada/`.
pub fn spawn_entrada_watcher(
    cfg: std::sync::Arc<AppConfig>,
    db: std::sync::Arc<Database>,
    queue_notify: std::sync::Arc<Notify>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let users_root = cfg.users_root_dir();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(32);

        let _watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            if let Ok(event) = res {
                if should_trigger_scan(&event.kind) {
                    let _ = tx.try_send(());
                }
            }
        })
        .and_then(|mut w| {
            if users_root.exists() {
                w.watch(&users_root, RecursiveMode::Recursive)?;
            }
            Ok(w)
        })
        .ok();

        loop {
            if let Ok(added) = scan_entradas_into_queue(&cfg, &db) {
                if added > 0 {
                    queue_notify.notify_one();
                }
            }
            tokio::select! {
                _ = rx.recv() => {}
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    })
}

/// Erros do watcher/scanner de ingestão.
#[derive(Debug, thiserror::Error)]
pub enum WatcherError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Config(#[from] ConfigError),
}
