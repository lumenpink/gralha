use serde::{Deserialize, Serialize};

/// Limite máximo de tentativas antes de mover o áudio para quarentena.
pub const MAX_JOB_ATTEMPTS: u32 = 3;

/// Extensões de áudio/vídeo suportadas na ingestão (equivalente à v1).
pub const ALLOWED_AUDIO_EXTENSIONS: &[&str] =
    &["mp3", "wav", "m4a", "ogg", "flac", "aac", "wma", "mp4"];

/// Estado persistido de um job na fila global de GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Processing,
    Done,
    Quarantined,
}

impl JobStatus {
    /// Representação textual armazenada no SQLite.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Processing => "processing",
            Self::Done => "done",
            Self::Quarantined => "quarantined",
        }
    }

    /// Interpreta estado armazenado no SQLite.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "processing" => Some(Self::Processing),
            "done" => Some(Self::Done),
            "quarantined" => Some(Self::Quarantined),
            _ => None,
        }
    }
}

/// Verifica se o nome do arquivo deve entrar na fila (ignora metadados de SO e não-áudios).
#[must_use]
pub fn is_supported_audio_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('.')
        || trimmed.starts_with("._")
        || trimmed.starts_with("~$")
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "desktop.ini" | "thumbs.db" | ".ds_store") {
        return false;
    }
    let Some((_, ext)) = lower.rsplit_once('.') else {
        return false;
    };
    ALLOWED_AUDIO_EXTENSIONS.contains(&ext)
}

/// Determina o próximo estado do job após uma falha com `attempts` falhas acumuladas.
#[must_use]
pub fn next_state_after_failure(attempts: u32) -> JobStatus {
    if attempts >= MAX_JOB_ATTEMPTS {
        JobStatus::Quarantined
    } else {
        JobStatus::Pending
    }
}

/// Gera nome sem colisão adicionando `_<timestamp>` antes da extensão caso `exists` retorne `true`.
pub fn non_colliding_filename<F>(filename: &str, timestamp: &str, mut exists: F) -> String
where
    F: FnMut(&str) -> bool,
{
    if !exists(filename) {
        return filename.to_string();
    }
    match filename.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}_{timestamp}.{ext}"),
        None => format!("{filename}_{timestamp}"),
    }
}
