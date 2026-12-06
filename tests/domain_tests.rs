use std::collections::HashSet;

use gralha::domain::chunking::{
    build_chunks, cosine_similarity, decode_f32_le, encode_f32_le, l2_normalize,
};
use gralha::domain::job::{
    is_supported_audio_filename, next_state_after_failure, non_colliding_filename, JobStatus,
    MAX_JOB_ATTEMPTS,
};
use gralha::domain::transcript::{
    assign_speakers_by_overlap, dominant_speaker, format_timestamp, render_formatted_txt,
    render_raw_txt, split_text_for_map_reduce, SpeakerTurn, TranscriptDocument, TranscriptSegment,
};

fn seg(start: f64, end: f64, speaker: Option<&str>, text: &str) -> TranscriptSegment {
    TranscriptSegment {
        start,
        end,
        speaker: speaker.map(str::to_string),
        text: text.to_string(),
        words: Vec::new(),
    }
}

#[test]
fn transcript_formats_timestamps_and_renders_v1_txt() {
    assert_eq!(format_timestamp(0.0), "00:00");
    assert_eq!(format_timestamp(74.9), "01:14");
    assert_eq!(format_timestamp(3735.0), "01:02:15");

    let segments = vec![
        seg(0.12, 4.85, Some("SPEAKER_00"), "Boa tarde, pessoal."),
        seg(14.0, 17.5, Some("SPEAKER_01"), "Tenho uma dúvida."),
        seg(3735.0, 3745.0, Some("SPEAKER_00"), "Excelente pergunta."),
    ];

    assert_eq!(dominant_speaker(&segments), "SPEAKER_00");

    let formatted = render_formatted_txt(&segments, "Docente");
    assert_eq!(
        formatted,
        "[00:00] Docente: Boa tarde, pessoal.\n\
         [00:14] Participante (SPEAKER_01): Tenho uma dúvida.\n\
         [01:02:15] Docente: Excelente pergunta.\n"
    );

    let raw = render_raw_txt(&segments);
    assert_eq!(
        raw,
        "Boa tarde, pessoal.\n\nTenho uma dúvida.\n\nExcelente pergunta.\n"
    );
}

#[test]
fn transcript_assigns_speakers_by_maximum_overlap() {
    let mut segments = vec![
        seg(0.0, 10.0, None, "Primeiro trecho"),
        seg(10.0, 20.0, None, "Segundo trecho"),
    ];
    let turns = vec![
        SpeakerTurn {
            start: 0.0,
            end: 3.0,
            speaker: "SPEAKER_01".to_string(),
        },
        SpeakerTurn {
            start: 3.0,
            end: 12.0,
            speaker: "SPEAKER_00".to_string(),
        },
        SpeakerTurn {
            start: 12.0,
            end: 20.0,
            speaker: "SPEAKER_01".to_string(),
        },
    ];

    assign_speakers_by_overlap(&mut segments, &turns);
    assert_eq!(segments[0].speaker.as_deref(), Some("SPEAKER_00"));
    assert_eq!(segments[1].speaker.as_deref(), Some("SPEAKER_01"));
}

#[test]
fn transcript_document_roundtrips_v1_json_schema() {
    let doc = TranscriptDocument {
        arquivo_audio: "Seo Alvonir 03 dez.m4a".to_string(),
        data_processamento: "2026-12-05T23:05:00-03:00".to_string(),
        segmentos: vec![seg(0.12, 4.85, Some("SPEAKER_00"), "Olá")],
    };
    let json = serde_json::to_string(&doc).expect("serialize");
    assert!(json.contains("\"arquivo_audio\""));
    assert!(json.contains("\"segmentos\""));
    let parsed: TranscriptDocument = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(parsed, doc);
}

#[test]
fn split_text_for_map_reduce_respects_line_boundaries() {
    let text = "linha1\nlinha2\nlinha3\nlinha4";
    let blocks = split_text_for_map_reduce(text, 14);
    assert_eq!(blocks, vec!["linha1\nlinha2", "linha3\nlinha4"]);
}

#[test]
fn chunking_groups_by_45s_or_600_chars_and_computes_cosine() {
    let segments = vec![
        seg(0.0, 20.0, Some("SPEAKER_00"), "Parte um."),
        seg(20.0, 46.0, Some("SPEAKER_01"), "Parte dois."),
        seg(46.0, 55.0, Some("SPEAKER_00"), "Parte três."),
    ];
    let chunks = build_chunks("aula.m4a", &segments, "Professora");
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].id, "aula.m4a__chunk_0");
    assert_eq!(chunks[0].falante_principal, "Professora");
    assert!(chunks[0].texto.contains("[Professora]: Parte um."));
    assert!(chunks[0]
        .texto
        .contains("[Participante (SPEAKER_01)]: Parte dois."));
    assert_eq!(chunks[1].id, "aula.m4a__chunk_1");

    let mut v1 = vec![3.0_f32, 4.0];
    let mut v2 = vec![6.0_f32, 8.0];
    l2_normalize(&mut v1);
    l2_normalize(&mut v2);
    assert!((cosine_similarity(&v1, &v2) - 1.0).abs() < 1e-5);

    let encoded = encode_f32_le(&v1);
    let decoded = decode_f32_le(&encoded);
    assert_eq!(decoded, v1);
}

#[test]
fn job_rules_filter_audio_files_and_quarantine_after_three_failures() {
    assert!(is_supported_audio_filename("Aula 01.M4A"));
    assert!(is_supported_audio_filename("gravacao.mp3"));
    assert!(!is_supported_audio_filename("desktop.ini"));
    assert!(!is_supported_audio_filename(".DS_Store"));
    assert!(!is_supported_audio_filename("._aula.m4a"));
    assert!(!is_supported_audio_filename("notas.txt"));

    assert_eq!(next_state_after_failure(1), JobStatus::Pending);
    assert_eq!(next_state_after_failure(2), JobStatus::Pending);
    assert_eq!(
        next_state_after_failure(MAX_JOB_ATTEMPTS),
        JobStatus::Quarantined
    );

    let existing: HashSet<String> = ["aula.m4a".to_string()].into_iter().collect();
    let chosen = non_colliding_filename("aula.m4a", "20261206_001000", |n| existing.contains(n));
    assert_eq!(chosen, "aula_20261206_001000.m4a");
}
