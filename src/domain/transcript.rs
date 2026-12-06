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

fn fold_diacritic(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        _ => c,
    }
}

fn normalize_for_dedup(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .map(fold_diacritic)
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Colapsa loops consecutivos de alucinação (quando frases equivalentes repetem > 2 vezes seguidas).
#[must_use]
pub fn deduplicate_consecutive_hallucinations(
    segments: Vec<TranscriptSegment>,
) -> Vec<TranscriptSegment> {
    let mut out: Vec<TranscriptSegment> = Vec::with_capacity(segments.len());
    let mut prev_norm = String::new();
    let mut run_len = 0usize;

    for seg in segments {
        let norm = normalize_for_dedup(&seg.text);
        if norm.is_empty() {
            continue;
        }
        if norm == prev_norm {
            run_len += 1;
            if run_len <= 2 {
                out.push(seg);
            } else if let Some(last) = out.last_mut() {
                last.end = last.end.max(seg.end);
            }
        } else {
            prev_norm = norm;
            run_len = 1;
            out.push(seg);
        }
    }
    out
}

/// Agrupa tokens BPE do Whisper em palavras com timestamps (`WordTiming`).
/// Cada token tem formato `(texto, inicio_seg, fim_seg, probabilidade)`.
#[must_use]
pub fn tokens_to_words(tokens: &[(String, f64, f64, f64)]) -> Vec<WordTiming> {
    let mut words: Vec<WordTiming> = Vec::new();
    for (raw, start, end, prob) in tokens {
        let trimmed = raw.trim();
        if trimmed.is_empty() || (trimmed.starts_with('[') && trimmed.ends_with(']')) {
            continue;
        }
        let starts_new = raw.starts_with(' ') || words.is_empty();
        if starts_new {
            words.push(WordTiming {
                word: trimmed.to_string(),
                start: *start,
                end: (*end).max(*start),
                score: Some(*prob),
                speaker: None,
            });
        } else if let Some(last) = words.last_mut() {
            last.word.push_str(trimmed);
            last.end = last.end.max(*end);
            if let Some(prev_score) = last.score {
                last.score = Some(prev_score.min(*prob));
            }
        }
    }
    words
}

/// Junta micro-segmentos contíguos do mesmo falante em frases completas e legíveis.
#[must_use]
pub fn merge_short_segments(
    segments: Vec<TranscriptSegment>,
    max_gap_secs: f64,
    max_chars: usize,
) -> Vec<TranscriptSegment> {
    let mut merged: Vec<TranscriptSegment> = Vec::with_capacity(segments.len());
    for seg in segments {
        let txt = seg.text.trim();
        if txt.is_empty() {
            continue;
        }
        let can_merge = merged.last().is_some_and(|prev| {
            let same_speaker = prev.speaker == seg.speaker;
            let gap = seg.start - prev.end;
            let prev_trimmed = prev.text.trim_end();
            let ends_sentence = prev_trimmed.ends_with('.')
                || prev_trimmed.ends_with('?')
                || prev_trimmed.ends_with('!');
            let combined_len = prev_trimmed.len() + 1 + txt.len();
            same_speaker && gap <= max_gap_secs && !ends_sentence && combined_len <= max_chars
        });

        if can_merge {
            if let Some(prev) = merged.last_mut() {
                prev.text = format!("{} {}", prev.text.trim_end(), txt);
                prev.end = prev.end.max(seg.end);
                prev.words.extend(seg.words);
            }
        } else {
            merged.push(seg);
        }
    }
    merged
}
