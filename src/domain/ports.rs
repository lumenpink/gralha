use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::domain::transcript::{SpeakerTurn, TranscriptSegment};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type ProgressCallback = Arc<dyn Fn(u8) + Send + Sync>;

/// Motor de transcrição de áudio PCM 16 kHz mono (`Vec<f32>`).
pub trait Transcriber: Send + Sync {
    fn transcribe(
        &self,
        samples_16k: &[f32],
        on_progress: ProgressCallback,
    ) -> Result<Vec<TranscriptSegment>, String>;
}

/// Motor de diarização de falantes sobre PCM 16 kHz mono.
pub trait Diarizer: Send + Sync {
    fn diarize(
        &self,
        samples_16k: &[f32],
        on_progress: ProgressCallback,
    ) -> Result<Vec<SpeakerTurn>, String>;
}

/// Motor de geração de embeddings L2-normalizados (`384` dimensões).
pub trait Embedder: Send + Sync {
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String>;
}

/// Motor de resumo pedagógico (ex.: Ollama local).
pub trait Summarizer: Send + Sync {
    fn summarize<'a>(
        &'a self,
        lesson_name: &'a str,
        full_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>>;
}

/// Autenticador externo (ex.: LLDAP read-only para HTTP Basic Auth do WebDAV).
pub trait LdapAuthenticator: Send + Sync {
    fn authenticate<'a>(
        &'a self,
        login: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>>;
}
