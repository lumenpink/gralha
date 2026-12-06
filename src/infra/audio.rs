use std::path::Path;

use thiserror::Error;
use tokio::process::Command;

/// Áudio decodificado em PCM f32 16 kHz mono.
#[derive(Debug, Clone)]
pub struct DecodedAudio {
    pub samples: Vec<f32>,
    pub duration_secs: f64,
}

/// Erros de decodificação ou medição de áudio via FFmpeg/FFprobe.
#[derive(Debug, Error)]
pub enum AudioError {
    #[error("falha ao executar ffmpeg/ffprobe: {0}")]
    Io(#[from] std::io::Error),
    #[error("ffmpeg retornou erro ({code:?}): {stderr}")]
    FfmpegFailed { code: Option<i32>, stderr: String },
    #[error("áudio decodificado está vazio")]
    EmptyAudio,
    #[error("saída inválida do ffprobe: {0}")]
    InvalidProbe(String),
}

/// Decodifica qualquer formato suportado para PCM f32 16 kHz mono via `ffmpeg`.
pub async fn decode_to_pcm_f32_16k(path: &Path) -> Result<DecodedAudio, AudioError> {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-nostdin")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(path)
        .arg("-ar")
        .arg("16000")
        .arg("-ac")
        .arg("1")
        .arg("-f")
        .arg("f32le")
        .arg("pipe:1");

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output().await?;
    if !output.status.success() {
        return Err(AudioError::FfmpegFailed {
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    let samples: Vec<f32> = output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&chunk| f32::from_le_bytes(chunk))
        .collect();

    if samples.is_empty() {
        return Err(AudioError::EmptyAudio);
    }

    let duration_secs = samples.len() as f64 / 16_000.0;
    Ok(DecodedAudio {
        samples,
        duration_secs,
    })
}

/// Mede a duração total em segundos de um arquivo de mídia via `ffprobe`.
pub async fn probe_duration_secs(path: &Path) -> Result<f64, AudioError> {
    let mut cmd = Command::new("ffprobe");
    cmd.arg("-v")
        .arg("error")
        .arg("-show_entries")
        .arg("format=duration")
        .arg("-of")
        .arg("default=noprint_wrappers=1:nokey=1")
        .arg(path);

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output().await?;
    if !output.status.success() {
        return Err(AudioError::FfmpegFailed {
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    raw.parse::<f64>()
        .map_err(|_| AudioError::InvalidProbe(raw))
}
