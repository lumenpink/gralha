use std::path::{Path, PathBuf};

use chrono::Local;
use thiserror::Error;

use crate::domain::job::non_colliding_filename;
use crate::domain::transcript::{
    render_formatted_txt, render_raw_txt, TranscriptDocument, TranscriptSegment,
};
use crate::infra::config::UserDirs;

/// Erros de exportação e arquivamento de aulas processadas.
#[derive(Debug, Error)]
pub enum ExportError {
    #[error("erro de I/O ao exportar aula: {0}")]
    Io(#[from] std::io::Error),
    #[error("erro ao serializar JSON da transcrição: {0}")]
    Json(#[from] serde_json::Error),
    #[error("arquivo de entrada sem nome válido")]
    InvalidFilename,
}

/// Arquiva o áudio em `acervo_audios/` (evitando sobrescrita) e grava JSON, TXT formatado e TXT puro atomicamente.
pub fn export_and_archive(
    entrada_path: &Path,
    user_dirs: &UserDirs,
    segments: &[TranscriptSegment],
    dominant_label: &str,
) -> Result<PathBuf, ExportError> {
    let orig_name = entrada_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .ok_or(ExportError::InvalidFilename)?;

    let ts = Local::now().format("%Y%m%d_%H%M%S").to_string();
    let final_name = non_colliding_filename(&orig_name, &ts, |candidate| {
        user_dirs.acervo_audios.join(candidate).exists()
    });
    let archived_path = user_dirs.acervo_audios.join(&final_name);

    std::fs::create_dir_all(&user_dirs.acervo_audios)?;
    move_file_cross_fs(entrada_path, &archived_path)?;

    let stem = archived_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .ok_or(ExportError::InvalidFilename)?;

    write_transcript_outputs(&final_name, &stem, user_dirs, segments, dominant_label)?;

    Ok(archived_path)
}

/// Exporta JSON, TXT formatado e TXT puro sem copiar nem arquivar o áudio em `acervo_audios/`.
/// Retorna `(final_audio_name, stem)`.
pub fn export_transcripts_without_archiving(
    orig_name: &str,
    user_dirs: &UserDirs,
    segments: &[TranscriptSegment],
    dominant_label: &str,
) -> Result<(String, String), ExportError> {
    let ts = Local::now().format("%Y%m%d_%H%M%S").to_string();
    let final_name = non_colliding_filename(orig_name, &ts, |candidate| {
        let stem = Path::new(candidate)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| candidate.to_string());
        user_dirs
            .transcricoes_json
            .join(format!("{stem}.json"))
            .exists()
    });
    let stem = Path::new(&final_name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .ok_or(ExportError::InvalidFilename)?;

    write_transcript_outputs(&final_name, &stem, user_dirs, segments, dominant_label)?;
    Ok((final_name, stem))
}

fn write_transcript_outputs(
    final_audio_name: &str,
    stem: &str,
    user_dirs: &UserDirs,
    segments: &[TranscriptSegment],
    dominant_label: &str,
) -> Result<(), ExportError> {
    let doc = TranscriptDocument {
        arquivo_audio: final_audio_name.to_string(),
        data_processamento: Local::now().to_rfc3339(),
        segmentos: segments.to_vec(),
    };
    let json_bytes = serde_json::to_vec_pretty(&doc)?;
    atomic_write(
        &user_dirs.transcricoes_json.join(format!("{stem}.json")),
        &json_bytes,
    )?;

    let formatted = render_formatted_txt(segments, dominant_label);
    if !formatted.is_empty() {
        atomic_write(
            &user_dirs.transcricoes_txt.join(format!("{stem}.txt")),
            formatted.as_bytes(),
        )?;
    }

    let raw = render_raw_txt(segments);
    if !raw.is_empty() {
        atomic_write(
            &user_dirs.transcricoes_txt.join(format!("{stem}_puro.txt")),
            raw.as_bytes(),
        )?;
    }
    Ok(())
}

/// Grava arquivo via `.tmp` + `rename` atômico no mesmo diretório.
pub fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_file_name(format!(
        ".{}.tmp",
        dest.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default()
    ));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

fn move_file_cross_fs(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            std::fs::copy(src, dst)?;
            std::fs::remove_file(src)?;
            Ok(())
        }
    }
}
