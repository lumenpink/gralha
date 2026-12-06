use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::domain::ports::{BoxFuture, Summarizer};
use crate::domain::transcript::{split_text_for_map_reduce, TranscriptDocument};
use crate::infra::config::AppConfig;
use crate::infra::db::Database;
use crate::pipeline::export::atomic_write;

/// Cliente Ollama para geração de resumos pedagógicos liberando VRAM (`keep_alive: 0`).
#[derive(Clone)]
pub struct OllamaSummarizer {
    pub base_url: String,
    pub model: String,
    pub num_ctx: usize,
    client: reqwest::Client,
}

#[derive(Serialize)]
struct OllamaGenerateRequest<'a> {
    model: &'a str,
    prompt: &'a str,
    stream: bool,
    keep_alive: u8,
    options: OllamaOptions,
}

#[derive(Serialize)]
struct OllamaOptions {
    num_ctx: usize,
    temperature: f32,
}

#[derive(Deserialize)]
struct OllamaGenerateResponse {
    response: String,
}

impl OllamaSummarizer {
    /// Cria cliente Ollama apontando para `base_url` (ex.: `http://127.0.0.1:11434`).
    #[must_use]
    pub fn new(base_url: String, model: String, num_ctx: usize) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .build()
            .unwrap_or_default();
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
            num_ctx,
            client,
        }
    }

    async fn generate(&self, prompt: &str) -> Result<String, String> {
        let url = format!("{}/api/generate", self.base_url);
        let payload = OllamaGenerateRequest {
            model: &self.model,
            prompt,
            stream: false,
            keep_alive: 0,
            options: OllamaOptions {
                num_ctx: self.num_ctx,
                temperature: 0.2,
            },
        };
        let resp = self
            .client
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("erro ao contatar Ollama em '{url}': {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("Ollama retornou status HTTP {}", resp.status()));
        }
        let body: OllamaGenerateResponse = resp
            .json()
            .await
            .map_err(|e| format!("resposta JSON inválida do Ollama: {e}"))?;
        Ok(body.response.trim().to_string())
    }
}

impl Summarizer for OllamaSummarizer {
    fn summarize<'a>(
        &'a self,
        lesson_name: &'a str,
        full_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            let blocks = split_text_for_map_reduce(full_text, 20_000);
            let base_content = if blocks.len() == 1 {
                blocks.into_iter().next().unwrap_or_default()
            } else {
                let total = blocks.len();
                let mut partials = Vec::new();
                for (idx, block) in blocks.into_iter().enumerate() {
                    let part_no = idx + 1;
                    let part_prompt = format!(
                        "Você é uma assistente pedagógica. Resuma em tópicos objetivos a parte {part_no}/{total} \
                         da aula '{lesson_name}', preservando conceitos, dúvidas de alunos e tarefas mencionadas:\n\n{block}"
                    );
                    match self.generate(&part_prompt).await {
                        Ok(partial) if !partial.is_empty() => {
                            partials.push(format!("### Parte {part_no}/{total}\n{partial}"));
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::warn!(%lesson_name, error = %err, "Ollama indisponível durante map-reduce");
                            return Ok(None);
                        }
                    }
                }
                if partials.is_empty() {
                    full_text.chars().take(24_000).collect()
                } else {
                    partials.join("\n\n")
                }
            };

            let clipped: String = base_content.chars().take(28_000).collect();
            let final_prompt = format!(
                "Você é uma assistente pedagógica organizando o registro de uma aula gravada ({lesson_name}).\n\
                 Com base exclusivamente no conteúdo abaixo, gere um resumo estruturado em Markdown contendo:\n\
                 1. **Tema Central da Aula**\n\
                 2. **Tópicos e Conceitos Abordados** (em tópicos objetivos)\n\
                 3. **Dúvidas ou Participações dos Alunos** (se houver)\n\
                 4. **Encaminhamentos, Tarefas ou Avaliações Mencionadas**\n\n\
                 Conteúdo:\n{clipped}\n"
            );

            match self.generate(&final_prompt).await {
                Ok(text) if !text.is_empty() => Ok(Some(text)),
                Ok(_) => Ok(None),
                Err(err) => {
                    tracing::warn!(%lesson_name, error = %err, "Ollama indisponível ou falhou ao resumir");
                    Ok(None)
                }
            }
        })
    }
}

/// Gera ou regenera o resumo em `resumos_md/<stem>.md` a partir de `transcricoes_json/<stem>.json`.
pub async fn summarize_lesson_on_disk(
    cfg: &AppConfig,
    db: &Database,
    summarizer: &dyn Summarizer,
    user_id: &str,
    stem: &str,
) -> Result<Option<PathBuf>, String> {
    let dirs = cfg.ensure_user_dirs(user_id).map_err(|e| e.to_string())?;
    let json_path = dirs.transcricoes_json.join(format!("{stem}.json"));
    if !json_path.exists() {
        return Err(format!(
            "transcrição '{}' não encontrada para '{}'",
            json_path.display(),
            user_id
        ));
    }

    let raw = std::fs::read_to_string(&json_path).map_err(|e| e.to_string())?;
    let doc: TranscriptDocument = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let plain_text: String = doc
        .segmentos
        .iter()
        .map(|s| s.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    if plain_text.is_empty() {
        return Ok(None);
    }

    let Some(body) = summarizer.summarize(stem, &plain_text).await? else {
        return Ok(None);
    };

    let md_path = dirs.resumos_md.join(format!("{stem}.md"));
    let full_md = format!("# Resumo: {stem}\n\n{body}\n");
    atomic_write(&md_path, full_md.as_bytes()).map_err(|e| e.to_string())?;

    let duration_secs = doc.segmentos.iter().map(|s| s.end).reduce(f64::max);
    db.upsert_lesson(user_id, stem, &doc.arquivo_audio, duration_secs, true)
        .map_err(|e| e.to_string())?;

    Ok(Some(md_path))
}
