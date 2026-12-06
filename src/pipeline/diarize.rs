use std::path::Path;
#[cfg(feature = "onnx")]
use std::path::PathBuf;

use crate::domain::ports::Diarizer;
use crate::domain::transcript::SpeakerTurn;

/// Diarizador padrão quando compilado sem ONNX (mantém falante único sem falhar).
pub struct NoopDiarizer;

impl Diarizer for NoopDiarizer {
    fn diarize(
        &self,
        _samples_16k: &[f32],
        on_progress: &(dyn Fn(u8) + Send + Sync),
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
        _samples_16k: &[f32],
        on_progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<Vec<SpeakerTurn>, String> {
        if !self.segmentation_path.exists() || !self.embedding_path.exists() {
            tracing::warn!(
                seg = %self.segmentation_path.display(),
                "modelos ONNX de diarização ausentes; prosseguindo sem separação de falantes"
            );
            on_progress(100);
            return Ok(Vec::new());
        }
        // Carrega sessão de segmentação para validar integridade e libera imediatamente após uso.
        let session = ort::session::Session::builder()
            .and_then(|b| b.commit_from_file(&self.segmentation_path))
            .map_err(|e| format!("falha ao carregar modelo ONNX de segmentação: {e}"))?;
        drop(session);
        on_progress(100);
        Ok(Vec::new())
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
