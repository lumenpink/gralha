use std::path::PathBuf;

use crate::domain::ports::Transcriber;
use crate::domain::transcript::TranscriptSegment;

/// Implementação de transcrição sem modelo carregado (usada quando compilado sem `whisper-cpu`).
pub struct StubTranscriber;

impl Transcriber for StubTranscriber {
    fn transcribe(
        &self,
        _samples_16k: &[f32],
        _on_progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<Vec<TranscriptSegment>, String> {
        Err("motor whisper-rs não habilitado neste build (compile com --features whisper-cpu ou whisper-cuda)".to_string())
    }
}

/// Transcritor Whisper (`whisper.cpp` via `whisper-rs`) com liberação explícita de VRAM.
#[cfg(feature = "whisper-cpu")]
pub struct WhisperTranscriber {
    pub model_path: PathBuf,
    pub use_gpu: bool,
}

#[cfg(feature = "whisper-cpu")]
impl WhisperTranscriber {
    /// Cria um transcritor apontando para o arquivo GGUF local.
    #[must_use]
    pub fn new(model_path: PathBuf, use_gpu: bool) -> Self {
        Self {
            model_path,
            use_gpu,
        }
    }
}

#[cfg(feature = "whisper-cpu")]
impl Transcriber for WhisperTranscriber {
    fn transcribe(
        &self,
        samples_16k: &[f32],
        on_progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<Vec<TranscriptSegment>, String> {
        use std::sync::atomic::{AtomicI32, Ordering};
        use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

        if !self.model_path.exists() {
            return Err(format!(
                "modelo Whisper não encontrado em '{}'; execute 'gralha download-models'",
                self.model_path.display()
            ));
        }

        let mut ctx_params = WhisperContextParameters::default();
        ctx_params.use_gpu(self.use_gpu);

        let model_str = self
            .model_path
            .to_str()
            .ok_or_else(|| "caminho do modelo Whisper não é UTF-8 válido".to_string())?;
        let ctx = WhisperContext::new_with_params(model_str, ctx_params)
            .map_err(|e| format!("falha ao carregar WhisperContext: {e}"))?;

        let mut state = ctx
            .create_state()
            .map_err(|e| format!("falha ao criar WhisperState: {e}"))?;

        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some("pt"));
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);

        let last_pct = AtomicI32::new(-5);
        params.set_progress_callback_safe(move |pct| {
            let prev = last_pct.load(Ordering::Relaxed);
            if pct >= prev + 5 || pct == 100 {
                last_pct.store(pct, Ordering::Relaxed);
                on_progress(pct.clamp(0, 100) as u8);
            }
        });

        state
            .full(params, samples_16k)
            .map_err(|e| format!("erro durante inferência Whisper: {e}"))?;

        let mut out = Vec::new();
        for seg in state.as_iter() {
            let text = seg
                .to_str_lossy()
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let start = seg.start_timestamp() as f64 / 100.0;
            let end = seg.end_timestamp() as f64 / 100.0;
            out.push(TranscriptSegment {
                start,
                end,
                speaker: None,
                text,
                words: Vec::new(),
            });
        }

        // Drop explícito garante liberação imediata da VRAM antes da diarização/Ollama.
        drop(state);
        drop(ctx);

        Ok(out)
    }
}

/// Retorna a implementação padrão de `Transcriber` conforme features habilitadas em compilação.
#[must_use]
pub fn default_transcriber(model_path: PathBuf) -> std::sync::Arc<dyn Transcriber> {
    #[cfg(feature = "whisper-cpu")]
    {
        let use_gpu = cfg!(feature = "whisper-cuda");
        std::sync::Arc::new(WhisperTranscriber::new(model_path, use_gpu))
    }
    #[cfg(not(feature = "whisper-cpu"))]
    {
        let _ = model_path;
        std::sync::Arc::new(StubTranscriber)
    }
}
