use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{HeaderValue, RANGE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::infra::config::WhisperVariant;
use crate::infra::telemetry::{TelemetryEvent, TelemetryHub};

/// Erros do baixador resiliente de modelos.
#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("erro HTTP ao baixar '{url}': {source}")]
    Http {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("resposta inesperada {status} para '{url}'")]
    UnexpectedStatus { url: String, status: StatusCode },
    #[error("travamento de rede ao baixar '{name}'")]
    Stalled { name: String },
    #[error("hash SHA256 divergente para '{name}': esperado {expected}, obtido {actual}")]
    ChecksumMismatch {
        name: String,
        expected: String,
        actual: String,
    },
    #[error("esgotadas {attempts} tentativas ao baixar '{name}': {last_error}")]
    Exhausted {
        name: String,
        attempts: usize,
        last_error: String,
    },
    #[error("erro de I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("erro ao serializar manifesto de verificação: {0}")]
    Json(#[from] serde_json::Error),
}

/// Especificação de um artefato para download.
#[derive(Debug, Clone)]
pub struct DownloadSpec {
    pub name: String,
    pub url: String,
    pub dest_path: PathBuf,
    pub expected_sha256: Option<String>,
}

/// Parâmetros de resiliência e detecção de travamento.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub stall_timeout: Duration,
    pub min_speed_bytes_per_sec: u64,
    pub max_retries: usize,
    pub retry_delay: Duration,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            stall_timeout: Duration::from_secs(30),
            min_speed_bytes_per_sec: 10 * 1024,
            max_retries: 40,
            retry_delay: Duration::from_secs(5),
        }
    }
}

/// Manifesto `.verified.json` para validação instantânea (< 1 ms) em execuções futuras.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedManifest {
    pub size: u64,
    pub sha256: String,
}

/// Lista padrão de modelos necessários (Whisper GGUF + Silero VAD + Diarização ONNX + Embeddings ONNX).
#[must_use]
pub fn default_model_specs(
    models_dir: &Path,
    whisper_variant: WhisperVariant,
) -> Vec<DownloadSpec> {
    let whisper_file = whisper_variant.filename();
    vec![
        DownloadSpec {
            name: format!("whisper-{whisper_file}"),
            url: format!(
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{whisper_file}"
            ),
            dest_path: models_dir.join("whisper").join(whisper_file),
            expected_sha256: None,
        },
        DownloadSpec {
            name: "silero-vad-v5.1.2".to_string(),
            url: "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin"
                .to_string(),
            dest_path: models_dir.join("whisper").join("ggml-silero-v5.1.2.bin"),
            expected_sha256: None,
        },
        DownloadSpec {
            name: "pyannote-segmentation-3.0".to_string(),
            url: "https://huggingface.co/csukuangfj/sherpa-onnx-pyannote-segmentation-3-0/resolve/main/model.onnx".to_string(),
            dest_path: models_dir.join("diarization").join("segmentation-3.0.onnx"),
            expected_sha256: None,
        },
        DownloadSpec {
            name: "speaker-embedding-eres2net".to_string(),
            url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx".to_string(),
            dest_path: models_dir.join("diarization").join("wespeaker.onnx"),
            expected_sha256: None,
        },
        DownloadSpec {
            name: "paraphrase-multilingual-MiniLM-L12-v2".to_string(),
            url: "https://huggingface.co/Xenova/paraphrase-multilingual-MiniLM-L12-v2/resolve/main/onnx/model_quantized.onnx".to_string(),
            dest_path: models_dir.join("embeddings").join("model_quantized.onnx"),
            expected_sha256: None,
        },
    ]
}

/// Executa download resiliente com retomada via `Range`, timeout por chunk e verificação SHA256.
pub async fn download_resilient(
    spec: &DownloadSpec,
    opts: &DownloadOptions,
    telemetry: Option<&TelemetryHub>,
) -> Result<PathBuf, DownloadError> {
    if is_already_verified(spec)? {
        return Ok(spec.dest_path.clone());
    }

    if let Some(parent) = spec.dest_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|source| DownloadError::Http {
            url: spec.url.clone(),
            source,
        })?;

    let part_path = part_path_for(&spec.dest_path);
    let mut last_error = String::new();

    for attempt in 1..=opts.max_retries.max(1) {
        match attempt_download(&client, spec, &part_path, opts, telemetry).await {
            Ok(()) => {
                let (size, sha256) = compute_file_sha256(&part_path).await?;
                if let Some(expected) = &spec.expected_sha256 {
                    if !sha256.eq_ignore_ascii_case(expected) {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        return Err(DownloadError::ChecksumMismatch {
                            name: spec.name.clone(),
                            expected: expected.clone(),
                            actual: sha256,
                        });
                    }
                }
                tokio::fs::rename(&part_path, &spec.dest_path).await?;
                write_verified_manifest(&spec.dest_path, &VerifiedManifest { size, sha256 })
                    .await?;
                return Ok(spec.dest_path.clone());
            }
            Err(DownloadError::UnexpectedStatus {
                status: StatusCode::RANGE_NOT_SATISFIABLE,
                ..
            }) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                last_error = "HTTP 416 Range Not Satisfiable (part removido)".to_string();
            }
            Err(err @ DownloadError::UnexpectedStatus { status, .. })
                if status.is_client_error()
                    && status != StatusCode::REQUEST_TIMEOUT
                    && status != StatusCode::TOO_MANY_REQUESTS =>
            {
                return Err(err);
            }
            Err(err) => {
                last_error = err.to_string();
                tracing::warn!(
                    model = %spec.name,
                    attempt,
                    max_retries = opts.max_retries,
                    error = %last_error,
                    "falha no download, reagendando retomada"
                );
                tokio::time::sleep(opts.retry_delay).await;
            }
        }
    }

    Err(DownloadError::Exhausted {
        name: spec.name.clone(),
        attempts: opts.max_retries.max(1),
        last_error,
    })
}

async fn attempt_download(
    client: &reqwest::Client,
    spec: &DownloadSpec,
    part_path: &Path,
    opts: &DownloadOptions,
    telemetry: Option<&TelemetryHub>,
) -> Result<(), DownloadError> {
    let existing_len = match tokio::fs::metadata(part_path).await {
        Ok(m) => m.len(),
        Err(_) => 0,
    };

    let mut req = client.get(&spec.url);
    if existing_len > 0 {
        let val =
            HeaderValue::from_str(&format!("bytes={existing_len}-")).expect("header Range válido");
        req = req.header(RANGE, val);
    }

    let resp = req.send().await.map_err(|source| DownloadError::Http {
        url: spec.url.clone(),
        source,
    })?;

    let status = resp.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        return Err(DownloadError::UnexpectedStatus {
            url: spec.url.clone(),
            status,
        });
    }
    if !status.is_success() {
        return Err(DownloadError::UnexpectedStatus {
            url: spec.url.clone(),
            status,
        });
    }

    let resuming = status == StatusCode::PARTIAL_CONTENT && existing_len > 0;
    let total_bytes = resp
        .content_length()
        .map(|len| if resuming { existing_len + len } else { len });

    let mut file = if resuming {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(part_path)
            .await?
    } else {
        tokio::fs::File::create(part_path).await?
    };

    let mut downloaded = if resuming { existing_len } else { 0 };
    let mut stream = resp.bytes_stream();
    let mut window_start = Instant::now();
    let mut window_bytes: u64 = 0;

    while let Some(chunk_res) = tokio::time::timeout(opts.stall_timeout, stream.next())
        .await
        .map_err(|_| DownloadError::Stalled {
            name: spec.name.clone(),
        })?
    {
        let chunk = chunk_res.map_err(|source| DownloadError::Http {
            url: spec.url.clone(),
            source,
        })?;
        file.write_all(&chunk).await?;
        let chunk_len = chunk.len() as u64;
        downloaded += chunk_len;
        window_bytes += chunk_len;

        if window_start.elapsed() >= Duration::from_secs(30) {
            let speed = window_bytes / window_start.elapsed().as_secs().max(1);
            if speed < opts.min_speed_bytes_per_sec {
                return Err(DownloadError::Stalled {
                    name: spec.name.clone(),
                });
            }
            window_start = Instant::now();
            window_bytes = 0;
        }

        if let Some(hub) = telemetry {
            let pct = total_bytes
                .filter(|&t| t > 0)
                .map(|t| ((downloaded.saturating_mul(100)) / t).min(100) as u8)
                .unwrap_or(0);
            hub.publish(TelemetryEvent::Downloading {
                model: spec.name.clone(),
                downloaded_bytes: downloaded,
                total_bytes,
                pct,
            });
        }
    }

    file.flush().await?;
    Ok(())
}

fn is_already_verified(spec: &DownloadSpec) -> Result<bool, DownloadError> {
    let manifest_path = manifest_path_for(&spec.dest_path);
    if !spec.dest_path.exists() || !manifest_path.exists() {
        return Ok(false);
    }
    let meta = std::fs::metadata(&spec.dest_path)?;
    let raw = std::fs::read_to_string(&manifest_path)?;
    let Ok(manifest) = serde_json::from_str::<VerifiedManifest>(&raw) else {
        return Ok(false);
    };
    if meta.len() != manifest.size {
        return Ok(false);
    }
    if let Some(expected) = &spec.expected_sha256 {
        return Ok(manifest.sha256.eq_ignore_ascii_case(expected));
    }
    Ok(true)
}

async fn write_verified_manifest(
    dest_path: &Path,
    manifest: &VerifiedManifest,
) -> Result<(), DownloadError> {
    let json = serde_json::to_string_pretty(manifest)?;
    tokio::fs::write(manifest_path_for(dest_path), json).await?;
    Ok(())
}

async fn compute_file_sha256(path: &Path) -> Result<(u64, String), DownloadError> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;

    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }

    Ok((total, hex::encode(hasher.finalize())))
}

fn part_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn manifest_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".verified.json");
    PathBuf::from(os)
}
