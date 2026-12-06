use std::path::Path;
use std::sync::Arc;

use crate::domain::chunking::{build_chunks, l2_normalize};
use crate::domain::ports::Embedder;
use crate::domain::transcript::{TranscriptDocument, TranscriptSegment};
use crate::infra::config::AppConfig;
use crate::infra::db::Database;

/// Embedder determinístico leve (384 dims L2) usado como fallback sem feature `onnx` e em testes rápidos.
pub struct HashFallbackEmbedder;

impl HashFallbackEmbedder {
    /// Gera embedding de 384 dimensões via hashing de palavras e trigramas.
    pub fn embed_single(&self, text: &str) -> Result<Vec<f32>, String> {
        let mut vec = vec![0.0_f32; 384];
        let lower = text.to_lowercase();
        for token in lower.split(|c: char| !c.is_alphanumeric()) {
            if token.is_empty() {
                continue;
            }
            let h = fnv1a_32(token.as_bytes()) as usize;
            vec[h % 384] += 1.0;
        }
        l2_normalize(&mut vec);
        Ok(vec)
    }
}

impl Embedder for HashFallbackEmbedder {
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        texts.iter().map(|t| self.embed_single(t)).collect()
    }
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5_u32;
    for &b in bytes {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Embedder multilíngue ONNX na CPU (`paraphrase-multilingual-MiniLM-L12-v2`, 384 dims).
#[cfg(feature = "onnx")]
pub struct FastEmbedder {
    model: std::sync::Mutex<fastembed::TextEmbedding>,
}

#[cfg(feature = "onnx")]
impl FastEmbedder {
    /// Inicializa o modelo multilíngue em CPU usando cache em `cache_dir`.
    pub fn try_new(cache_dir: &Path) -> Result<Self, String> {
        let env = crate::pipeline::shared_ort_environment()?;
        let opts =
            fastembed::TextInitOptions::new(fastembed::EmbeddingModel::ParaphraseMLMiniLML12V2Q)
                .with_cache_dir(cache_dir.to_path_buf())
                .with_environment(env)
                .with_show_download_progress(false);
        let model = fastembed::TextEmbedding::try_new(opts)
            .map_err(|e| format!("falha ao inicializar fastembed: {e}"))?;
        Ok(Self {
            model: std::sync::Mutex::new(model),
        })
    }
}

#[cfg(feature = "onnx")]
impl Embedder for FastEmbedder {
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let mut guard = self
            .model
            .lock()
            .map_err(|_| "lock de fastembed corrompido".to_string())?;
        let mut vecs = guard
            .embed(texts, None)
            .map_err(|e| format!("erro ao gerar embeddings: {e}"))?;
        for v in &mut vecs {
            l2_normalize(v);
        }
        Ok(vecs)
    }
}

/// Constrói o embedder padrão conforme feature `onnx`.
#[must_use]
pub fn default_embedder(embeddings_dir: &Path) -> Arc<dyn Embedder> {
    #[cfg(feature = "onnx")]
    {
        match FastEmbedder::try_new(embeddings_dir) {
            Ok(fe) => return Arc::new(fe),
            Err(err) => {
                tracing::warn!(error = %err, "fastembed indisponível, usando fallback determinístico");
            }
        }
    }
    let _ = embeddings_dir;
    Arc::new(HashFallbackEmbedder)
}

/// Indexa os segmentos de uma aula no SQLite para `user_id`.
#[allow(clippy::too_many_arguments)]
pub fn index_lesson_segments(
    db: &Database,
    embedder: &dyn Embedder,
    user_id: &str,
    stem: &str,
    audio_filename: &str,
    duration_secs: Option<f64>,
    has_summary: bool,
    segments: &[TranscriptSegment],
    dominant_label: &str,
) -> Result<(), String> {
    let chunks = build_chunks(audio_filename, segments, dominant_label);
    if !chunks.is_empty() {
        let texts: Vec<String> = chunks.iter().map(|c| c.texto.clone()).collect();
        let vectors = embedder.embed_batch(&texts)?;
        let pairs: Vec<_> = chunks.into_iter().zip(vectors).collect();
        db.upsert_chunks(user_id, &pairs)
            .map_err(|e| e.to_string())?;
    }
    db.upsert_lesson(user_id, stem, audio_filename, duration_secs, has_summary)
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Reindexa todas as transcrições `.json` de uma usuária no SQLite.
pub fn reindex_user_lessons(
    cfg: &AppConfig,
    db: &Database,
    embedder: &dyn Embedder,
    user_id: &str,
) -> Result<usize, String> {
    let user = db
        .ensure_user(user_id, None, None, &cfg.default_speaker_label)
        .map_err(|e| e.to_string())?;
    let dirs = cfg.ensure_user_dirs(user_id).map_err(|e| e.to_string())?;

    if !dirs.transcricoes_json.is_dir() {
        return Ok(0);
    }

    let mut count = 0usize;
    let entries = std::fs::read_dir(&dirs.transcricoes_json).map_err(|e| e.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let doc: TranscriptDocument = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let has_summary = dirs.resumos_md.join(format!("{stem}.md")).exists();
        let duration_secs = doc.segmentos.iter().map(|s| s.end).reduce(f64::max);

        index_lesson_segments(
            db,
            embedder,
            user_id,
            &stem,
            &doc.arquivo_audio,
            duration_secs,
            has_summary,
            &doc.segmentos,
            &user.dominant_speaker_label,
        )?;
        count += 1;
    }

    Ok(count)
}

/// Importa acervo existente da v1 (`acervo_audios/`, `transcricoes_json/`, `transcricoes_txt/`, `resumos_md/`) para uma usuária.
pub fn import_v1_archive(
    cfg: &AppConfig,
    db: &Database,
    embedder: &dyn Embedder,
    user_id: &str,
    from_dir: &Path,
) -> Result<usize, String> {
    let dirs = cfg.ensure_user_dirs(user_id).map_err(|e| e.to_string())?;

    let folder_pairs = [
        ("acervo_audios", &dirs.acervo_audios),
        ("transcricoes_json", &dirs.transcricoes_json),
        ("transcricoes_txt", &dirs.transcricoes_txt),
        ("resumos_md", &dirs.resumos_md),
    ];

    for (subdir, target_dir) in folder_pairs {
        let src_dir = from_dir.join(subdir);
        if !src_dir.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(&src_dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let src_path = entry.path();
            if !src_path.is_file() {
                continue;
            }
            let Some(name) = src_path.file_name() else {
                continue;
            };
            let dst_path = target_dir.join(name);
            if !dst_path.exists() {
                std::fs::copy(&src_path, &dst_path).map_err(|e| e.to_string())?;
            }
        }
    }

    reindex_user_lessons(cfg, db, embedder, user_id)
}
