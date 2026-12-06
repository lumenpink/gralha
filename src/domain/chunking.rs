use serde::{Deserialize, Serialize};

use crate::domain::transcript::{display_speaker_label, dominant_speaker, TranscriptSegment};

/// Limites idênticos à v1 para agrupamento semântico dos segmentos.
pub const MAX_CHUNK_DURATION_SECS: f64 = 45.0;
pub const MAX_CHUNK_CHARS: usize = 600;

/// Bloco de transcrição indexado para busca semântica.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioChunk {
    pub id: String,
    pub arquivo_audio: String,
    pub inicio_seg: f64,
    pub fim_seg: f64,
    pub falante_principal: String,
    pub texto: String,
}

/// Agrupa segmentos em chunks de até 45s ou 600 caracteres mantendo compatibilidade com a v1.
#[must_use]
pub fn build_chunks(
    arquivo_audio: &str,
    segments: &[TranscriptSegment],
    dominant_label: &str,
) -> Vec<AudioChunk> {
    let dom = dominant_speaker(segments);
    let mut chunks = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut start_opt: Option<f64> = None;
    let mut end_val: f64 = 0.0;
    let mut current_speaker = dominant_label.to_string();

    for seg in segments {
        let text = seg.text.trim();
        if text.is_empty() {
            continue;
        }
        let label = display_speaker_label(seg.speaker.as_deref(), &dom, dominant_label);
        let seg_start = seg.start.max(0.0);
        let seg_end = seg.end.max(seg_start);

        if start_opt.is_none() {
            start_opt = Some(seg_start);
            current_speaker = label.clone();
        }
        parts.push(format!("[{label}]: {text}"));
        end_val = seg_end;

        let start_val = start_opt.unwrap_or(seg_start);
        let joined_len: usize =
            parts.iter().map(String::len).sum::<usize>() + parts.len().saturating_sub(1);
        if (end_val - start_val) >= MAX_CHUNK_DURATION_SECS || joined_len >= MAX_CHUNK_CHARS {
            let idx = chunks.len();
            chunks.push(AudioChunk {
                id: format!("{arquivo_audio}__chunk_{idx}"),
                arquivo_audio: arquivo_audio.to_string(),
                inicio_seg: round2(start_val),
                fim_seg: round2(end_val),
                falante_principal: current_speaker.clone(),
                texto: parts.join(" "),
            });
            parts.clear();
            start_opt = None;
        }
    }

    if let Some(start_val) = start_opt {
        if !parts.is_empty() {
            let idx = chunks.len();
            chunks.push(AudioChunk {
                id: format!("{arquivo_audio}__chunk_{idx}"),
                arquivo_audio: arquivo_audio.to_string(),
                inicio_seg: round2(start_val),
                fim_seg: round2(end_val.max(start_val)),
                falante_principal: current_speaker,
                texto: parts.join(" "),
            });
        }
    }

    chunks
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

/// Normaliza um vetor em norma L2 (no local).
pub fn l2_normalize(vec: &mut [f32]) {
    let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in vec {
            *v /= norm;
        }
    }
}

/// Calcula similaridade cosseno entre dois vetores (seguro mesmo se comprimentos diferirem).
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f32;
    let mut norm_a = 0.0_f32;
    let mut norm_b = 0.0_f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom > 0.0 {
        dot / denom
    } else {
        0.0
    }
}

/// Serializa fatia `f32` para bytes little-endian (armazenamento compacto em `BLOB` SQLite).
#[must_use]
pub fn encode_f32_le(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Desserializa bytes little-endian para `Vec<f32>`.
#[must_use]
pub fn decode_f32_le(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&chunk| f32::from_le_bytes(chunk))
        .collect()
}
