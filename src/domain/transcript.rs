use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Alinhamento temporal opcional em nível de palavra (compatível com o JSON da v1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WordTiming {
    pub word: String,
    pub start: f64,
    pub end: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

/// Segmento de fala transcrito com intervalo temporal e falante bruto.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub start: f64,
    pub end: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<WordTiming>,
}

/// Documento JSON canônico salvo em `transcricoes_json/<stem>.json` (contrato v1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptDocument {
    pub arquivo_audio: String,
    pub data_processamento: String,
    pub segmentos: Vec<TranscriptSegment>,
}

/// Turno de fala detectado pelo motor de diarização.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakerTurn {
    pub start: f64,
    pub end: f64,
    pub speaker: String,
}

/// Identifica o falante com maior tempo acumulado de fala (fallback `SPEAKER_00`).
#[must_use]
pub fn dominant_speaker(segments: &[TranscriptSegment]) -> String {
    let mut totals: HashMap<&str, f64> = HashMap::new();
    for seg in segments {
        let Some(sp) = seg.speaker.as_deref() else {
            continue;
        };
        let dur = (seg.end - seg.start).max(0.0);
        *totals.entry(sp).or_insert(0.0) += dur;
    }
    totals
        .into_iter()
        .max_by(|(sp_a, dur_a), (sp_b, dur_b)| {
            dur_a
                .partial_cmp(dur_b)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| sp_b.cmp(sp_a))
        })
        .map_or_else(|| "SPEAKER_00".to_string(), |(sp, _)| sp.to_string())
}

/// Formata segundos em `MM:SS` (< 1h) ou `HH:MM:SS` (>= 1h).
#[must_use]
pub fn format_timestamp(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let s = total % 60;
    let m = (total / 60) % 60;
    let h = total / 3600;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Converte um ID de falante bruto para o rótulo amigável da usuária.
#[must_use]
pub fn display_speaker_label(
    raw_speaker: Option<&str>,
    dominant_raw: &str,
    dominant_label: &str,
) -> String {
    let sp = raw_speaker.unwrap_or(dominant_raw);
    if sp == dominant_raw {
        dominant_label.to_string()
    } else {
        format!("Participante ({sp})")
    }
}

/// Renderiza o arquivo `<stem>.txt` formatado com timestamps e falantes.
#[must_use]
pub fn render_formatted_txt(segments: &[TranscriptSegment], dominant_label: &str) -> String {
    let dom = dominant_speaker(segments);
    let mut lines = Vec::new();
    for seg in segments {
        let txt = seg.text.trim();
        if txt.is_empty() {
            continue;
        }
        let label = display_speaker_label(seg.speaker.as_deref(), &dom, dominant_label);
        lines.push(format!(
            "[{}] {}: {}",
            format_timestamp(seg.start),
            label,
            txt
        ));
    }
    if lines.is_empty() {
        String::new()
    } else {
        let mut out = lines.join("\n");
        out.push('\n');
        out
    }
}

/// Renderiza o arquivo `<stem>_puro.txt` com texto corrido separado por linha em branco.
#[must_use]
pub fn render_raw_txt(segments: &[TranscriptSegment]) -> String {
    let parts: Vec<&str> = segments
        .iter()
        .map(|s| s.text.trim())
        .filter(|t| !t.is_empty())
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        let mut out = parts.join("\n\n");
        out.push('\n');
        out
    }
}

/// Atribui `speaker` a cada segmento pela maior sobreposição temporal com os turnos diarizados.
pub fn assign_speakers_by_overlap(segments: &mut [TranscriptSegment], turns: &[SpeakerTurn]) {
    if turns.is_empty() {
        return;
    }
    for seg in segments {
        let mut best: Option<(&str, f64)> = None;
        for turn in turns {
            let overlap = (seg.end.min(turn.end) - seg.start.max(turn.start)).max(0.0);
            if overlap > 0.0 && best.is_none_or(|(_, best_ov)| overlap > best_ov) {
                best = Some((turn.speaker.as_str(), overlap));
            }
        }
        if let Some((speaker, _)) = best {
            seg.speaker = Some(speaker.to_string());
        } else if seg.speaker.is_none() {
            seg.speaker = Some("SPEAKER_00".to_string());
        }
    }
}

/// Divide um texto longo em blocos de até `max_chars` respeitando quebras de linha.
#[must_use]
pub fn split_text_for_map_reduce(text: &str, max_chars: usize) -> Vec<String> {
    if text.chars().count() <= max_chars || max_chars == 0 {
        return vec![text.to_string()];
    }

    let mut blocks = Vec::new();
    let mut current = Vec::new();
    let mut current_len = 0usize;

    for line in text.lines() {
        let line_len = line.chars().count();
        if current_len + line_len + 1 > max_chars && !current.is_empty() {
            blocks.push(current.join("\n"));
            current.clear();
            current_len = 0;
        }
        current.push(line);
        current_len += line_len + 1;
    }

    if !current.is_empty() {
        blocks.push(current.join("\n"));
    }
    blocks
}
