use std::path::Path;
#[cfg(feature = "onnx")]
use std::path::PathBuf;

use crate::domain::ports::{Diarizer, ProgressCallback};
use crate::domain::transcript::SpeakerTurn;

/// Diarizador padrão quando compilado sem ONNX (mantém falante único sem falhar).
pub struct NoopDiarizer;

impl Diarizer for NoopDiarizer {
    fn diarize(
        &self,
        _samples_16k: &[f32],
        on_progress: ProgressCallback,
    ) -> Result<Vec<SpeakerTurn>, String> {
        on_progress(100);
        Ok(Vec::new())
    }
}

/// Diarizador baseado em ONNX Runtime (`segmentation-3.0.onnx` + `wespeaker.onnx`).
#[cfg(feature = "onnx")]
pub struct OnnxDiarizer {
    pub segmentation_path: PathBuf,
    pub embedding_path: PathBuf,
}

#[cfg(feature = "onnx")]
impl OnnxDiarizer {
    /// Cria diarizador apontando para os pesos ONNX locais.
    #[must_use]
    pub fn new(diarization_dir: &Path) -> Self {
        Self {
            segmentation_path: diarization_dir.join("segmentation-3.0.onnx"),
            embedding_path: diarization_dir.join("wespeaker.onnx"),
        }
    }
}

#[cfg(feature = "onnx")]
impl Diarizer for OnnxDiarizer {
    fn diarize(
        &self,
        samples_16k: &[f32],
        on_progress: ProgressCallback,
    ) -> Result<Vec<SpeakerTurn>, String> {
        use crate::domain::diarization::{
            cluster_speaker_embeddings, compute_fbank_80, decode_pyannote_powerset, SpeechRegion,
        };

        if !self.segmentation_path.exists() || !self.embedding_path.exists() {
            tracing::warn!(
                seg = %self.segmentation_path.display(),
                "modelos ONNX de diarização ausentes; prosseguindo sem separação de falantes"
            );
            on_progress(100);
            return Ok(Vec::new());
        }

        if samples_16k.is_empty() {
            on_progress(100);
            return Ok(Vec::new());
        }

        let ort_env = crate::pipeline::shared_ort_environment()?;

        // Passo 1: Segmentação Pyannote 3.0 em janelas de 10 segundos (160.000 amostras).
        const WINDOW_SAMPLES: usize = 160_000;
        const WINDOW_SECS: f64 = 10.0;

        let mut seg_session = ort::session::Session::builder(&ort_env)
            .and_then(|mut b| b.commit_from_file(&self.segmentation_path))
            .map_err(|e| format!("falha ao carregar modelo ONNX de segmentação: {e}"))?;

        let seg_in_name = seg_session
            .inputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| "modelo de segmentação sem entrada".to_string())?;
        let seg_out_name = seg_session
            .outputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| "modelo de segmentação sem saída".to_string())?;

        let total_windows = samples_16k.len().div_ceil(WINDOW_SAMPLES);
        let mut all_regions: Vec<SpeechRegion> = Vec::new();

        for (w_idx, chunk) in samples_16k.chunks(WINDOW_SAMPLES).enumerate() {
            let mut window = vec![0.0_f32; WINDOW_SAMPLES];
            window[..chunk.len()].copy_from_slice(chunk);

            let input_tensor =
                ort::value::Tensor::from_array(([1usize, 1, WINDOW_SAMPLES], window))
                    .map_err(|e| format!("falha ao criar tensor de segmentação: {e}"))?;
            let outputs = seg_session
                .run(ort::inputs![seg_in_name.as_str() => input_tensor])
                .map_err(|e| format!("falha na inferência de segmentação: {e}"))?;

            let (shape, data) = outputs[seg_out_name.as_str()]
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("falha ao extrair saída de segmentação: {e}"))?;

            let num_frames = shape.get(1).copied().unwrap_or(0) as usize;
            let num_classes = shape.get(2).copied().unwrap_or(0) as usize;
            if num_frames > 0 && num_classes == 7 && data.len() >= num_frames * 7 {
                let frame_step = WINDOW_SECS / (num_frames as f64);
                let frames: Vec<[f32; 7]> = data[..num_frames * 7].as_chunks::<7>().0.to_vec();
                let mut regs =
                    decode_pyannote_powerset(&frames, (w_idx as f64) * WINDOW_SECS, frame_step);
                let max_end = (w_idx as f64) * WINDOW_SECS + (chunk.len() as f64 / 16_000.0);
                for r in &mut regs {
                    r.end = r.end.min(max_end);
                }
                regs.retain(|r| r.end - r.start >= 0.35);
                all_regions.extend(regs);
            }

            let pct = (((w_idx + 1) * 50) / total_windows.max(1)).min(50) as u8;
            on_progress(pct);
        }

        // Libera sessão de segmentação imediatamente.
        drop(seg_session);

        if all_regions.is_empty() {
            on_progress(100);
            return Ok(Vec::new());
        }

        // Passo 2: Extrair embeddings de voz (`wespeaker.onnx`) por região de fala >= 0.5s.
        let mut emb_session = ort::session::Session::builder(&ort_env)
            .and_then(|mut b| b.commit_from_file(&self.embedding_path))
            .map_err(|e| format!("falha ao carregar modelo ONNX de speaker embedding: {e}"))?;

        let emb_in_name = emb_session
            .inputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| "modelo de speaker embedding sem entrada".to_string())?;
        let emb_out_name = emb_session
            .outputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| "modelo de speaker embedding sem saída".to_string())?;

        let mut region_embeddings: Vec<(f64, f64, Vec<f32>)> = Vec::new();
        let total_regions = all_regions.len();

        for (r_idx, reg) in all_regions.iter().enumerate() {
            let s_idx = ((reg.start * 16_000.0).floor() as usize).min(samples_16k.len());
            let e_idx = ((reg.end * 16_000.0).ceil() as usize).min(samples_16k.len());
            if e_idx.saturating_sub(s_idx) >= 8_000 {
                let fbank = compute_fbank_80(&samples_16k[s_idx..e_idx]);
                if !fbank.is_empty() {
                    let t_len = fbank.len();
                    let flat: Vec<f32> =
                        fbank.into_iter().flat_map(|row| row.into_iter()).collect();
                    let input_tensor = ort::value::Tensor::from_array(([1usize, t_len, 80], flat))
                        .map_err(|e| format!("falha ao criar tensor de fbank: {e}"))?;
                    let outputs = emb_session
                        .run(ort::inputs![emb_in_name.as_str() => input_tensor])
                        .map_err(|e| format!("falha na inferência de speaker embedding: {e}"))?;
                    let (_shape, data) = outputs[emb_out_name.as_str()]
                        .try_extract_tensor::<f32>()
                        .map_err(|e| format!("falha ao extrair embedding de falante: {e}"))?;
                    if !data.is_empty() {
                        region_embeddings.push((reg.start, reg.end, data.to_vec()));
                    }
                }
            }
            let pct = (50 + ((r_idx + 1) * 50) / total_regions.max(1)).min(100) as u8;
            on_progress(pct);
        }

        drop(emb_session);

        // Passo 3: Agrupar embeddings por similaridade cosseno.
        let turns = cluster_speaker_embeddings(&region_embeddings, 0.35);
        on_progress(100);
        Ok(turns)
    }
}

/// Constrói o diarizador adequado conforme features ativas.
#[must_use]
pub fn default_diarizer(diarization_dir: &Path) -> std::sync::Arc<dyn Diarizer> {
    #[cfg(feature = "onnx")]
    {
        std::sync::Arc::new(OnnxDiarizer::new(diarization_dir))
    }
    #[cfg(not(feature = "onnx"))]
    {
        let _ = diarization_dir;
        std::sync::Arc::new(NoopDiarizer)
    }
}
