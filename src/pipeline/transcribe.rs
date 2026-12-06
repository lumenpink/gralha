use std::path::PathBuf;

use crate::domain::ports::{ProgressCallback, Transcriber};
use crate::domain::transcript::TranscriptSegment;

/// Implementação de transcrição sem modelo carregado (usada quando compilado sem `whisper-cpu`).
pub struct StubTranscriber;

impl Transcriber for StubTranscriber {
    fn transcribe(
        &self,
        _samples_16k: &[f32],
        _on_progress: ProgressCallback,
    ) -> Result<Vec<TranscriptSegment>, String> {
        Err("motor whisper-rs não habilitado neste build (compile com --features whisper-cpu ou whisper-cuda)".to_string())
    }
}

/// Transcritor Whisper (`whisper.cpp` via `whisper-rs`) com BeamSearch, Silero VAD, DTW e liberação explícita de VRAM.
#[cfg(feature = "whisper-cpu")]
pub struct WhisperTranscriber {
    pub model_path: PathBuf,
    pub vad_model_path: Option<PathBuf>,
    pub use_gpu: bool,
    pub beam_size: i32,
}

#[cfg(feature = "whisper-cpu")]
impl WhisperTranscriber {
    /// Cria um transcritor apontando para o arquivo GGUF local e modelo VAD opcional.
    #[must_use]
    pub fn new(
        model_path: PathBuf,
        vad_model_path: Option<PathBuf>,
        use_gpu: bool,
        beam_size: i32,
    ) -> Self {
        Self {
            model_path,
            vad_model_path,
            use_gpu,
            beam_size: beam_size.clamp(1, 10),
        }
    }
}

#[cfg(feature = "whisper-cpu")]
impl Transcriber for WhisperTranscriber {
    fn transcribe(
        &self,
        samples_16k: &[f32],
        on_progress: ProgressCallback,
    ) -> Result<Vec<TranscriptSegment>, String> {
        use crate::domain::transcript::{deduplicate_consecutive_hallucinations, tokens_to_words};
        use std::sync::atomic::{AtomicI32, Ordering};
        use std::sync::Once;
        use whisper_rs::{
            DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext,
            WhisperContextParameters,
        };

        static HOOKS_ONCE: Once = Once::new();
        HOOKS_ONCE.call_once(whisper_rs::install_logging_hooks);

        if !self.model_path.exists() {
            return Err(format!(
                "modelo Whisper não encontrado em '{}'; execute 'gralha download-models'",
                self.model_path.display()
            ));
        }

        let mut ctx_params = WhisperContextParameters::default();
        ctx_params.use_gpu(self.use_gpu);
        ctx_params.dtw_parameters(DtwParameters {
            mode: DtwMode::ModelPreset {
                model_preset: DtwModelPreset::LargeV3Turbo,
            },
            ..Default::default()
        });

        let model_str = self
            .model_path
            .to_str()
            .ok_or_else(|| "caminho do modelo Whisper não é UTF-8 válido".to_string())?;
        let ctx = WhisperContext::new_with_params(model_str, ctx_params)
            .map_err(|e| format!("falha ao carregar WhisperContext: {e}"))?;

        let mut state = ctx
            .create_state()
            .map_err(|e| format!("falha ao criar WhisperState: {e}"))?;

        let mut params = FullParams::new(SamplingStrategy::BeamSearch {
            beam_size: self.beam_size,
            patience: -1.0,
        });
        params.set_language(Some("pt"));
        params.set_no_context(true);
        params.set_suppress_blank(true);
        params.set_suppress_nst(true);
        params.set_temperature(0.0);
        params.set_temperature_inc(0.2);
        params.set_entropy_thold(2.4);
        params.set_logprob_thold(-1.0);
        params.set_no_speech_thold(0.6);
        params.set_max_initial_ts(1.0);
        params.set_token_timestamps(true);
        params.set_split_on_word(true);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);

        if let Some(vad_path) = &self.vad_model_path {
            if vad_path.is_file() {
                if let Some(vad_str) = vad_path.to_str() {
                    params.set_vad_model_path(Some(vad_str));
                    params.enable_vad(true);
                }
            }
        }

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

            let n_tok = seg.n_tokens();
            let mut raw_tokens = Vec::with_capacity(n_tok.max(0) as usize);
            for t_idx in 0..n_tok {
                if let Some(tok) = seg.get_token(t_idx) {
                    if let Ok(tok_str) = tok.to_str_lossy() {
                        let td = tok.token_data();
                        let t0 = (td.t0 as f64 / 100.0).max(start);
                        let t1 = (td.t1 as f64 / 100.0).max(t0);
                        let prob = f64::from(tok.token_probability());
                        raw_tokens.push((tok_str.into_owned(), t0, t1, prob));
                    }
                }
            }
            let words = tokens_to_words(&raw_tokens);

            out.push(TranscriptSegment {
                start,
                end,
                speaker: None,
                text,
                words,
            });
        }

        // Drop explícito garante liberação imediata da VRAM antes da diarização/Ollama.
        drop(state);
        drop(ctx);

        Ok(deduplicate_consecutive_hallucinations(out))
    }
}

/// Retorna a implementação padrão de `Transcriber` conforme features habilitadas em compilação.
#[must_use]
pub fn default_transcriber(
    model_path: PathBuf,
    vad_model_path: Option<PathBuf>,
    beam_size: i32,
) -> std::sync::Arc<dyn Transcriber> {
    #[cfg(feature = "whisper-cpu")]
    {
        let use_gpu = cfg!(feature = "whisper-cuda");
        std::sync::Arc::new(WhisperTranscriber::new(
            model_path,
            vad_model_path,
            use_gpu,
            beam_size,
        ))
    }
    #[cfg(not(feature = "whisper-cpu"))]
    {
        let _ = (model_path, vad_model_path, beam_size);
        std::sync::Arc::new(StubTranscriber)
    }
}
