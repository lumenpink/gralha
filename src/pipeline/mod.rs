pub mod diarize;
pub mod export;
pub mod index;
pub mod summarize;
pub mod transcribe;
pub mod watcher;

#[cfg(feature = "onnx")]
pub fn shared_ort_environment() -> Result<ort::environment::Environment, String> {
    use std::sync::OnceLock;
    static ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| {
        ort::init()
            .with_name("gralha")
            .build()
            .map_err(|e| format!("falha ao inicializar ambiente ONNX Runtime: {e}"))
    })
    .clone()
}

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::Notify;

use crate::domain::chunking::build_chunks;
use crate::domain::job::JobStatus;
use crate::domain::ports::{Diarizer, Embedder, Summarizer, Transcriber};
use crate::domain::transcript::{
    assign_speakers_by_overlap, dominant_speaker, merge_short_segments,
};
use crate::infra::audio::decode_to_pcm_f32_16k;
use crate::infra::config::AppConfig;
use crate::infra::db::Database;
use crate::infra::telemetry::{TelemetryEvent, TelemetryHub};
use crate::pipeline::export::{
    atomic_write, export_and_archive, export_transcripts_without_archiving,
};
use crate::pipeline::watcher::{quarantine_file, wait_until_file_stable};

/// Conjunto de motores injetáveis do pipeline (permite fakes determinísticos em testes).
#[derive(Clone)]
pub struct PipelineEngines {
    pub transcriber: Arc<dyn Transcriber>,
    pub diarizer: Arc<dyn Diarizer>,
    pub embedder: Arc<dyn Embedder>,
    pub summarizer: Arc<dyn Summarizer>,
}

/// Orquestrador sequencial da fila única de GPU.
#[derive(Clone)]
pub struct PipelineWorker {
    pub cfg: Arc<AppConfig>,
    pub db: Arc<Database>,
    pub telemetry: TelemetryHub,
    pub queue_notify: Arc<Notify>,
    pub engines: PipelineEngines,
    pub stability_interval: Duration,
}

impl PipelineWorker {
    /// Cria uma instância do worker sequencial.
    #[must_use]
    pub fn new(
        cfg: Arc<AppConfig>,
        db: Arc<Database>,
        telemetry: TelemetryHub,
        queue_notify: Arc<Notify>,
        engines: PipelineEngines,
        stability_interval: Duration,
    ) -> Self {
        Self {
            cfg,
            db,
            telemetry,
            queue_notify,
            engines,
            stability_interval,
        }
    }

    /// Consome e processa o próximo job pendente da fila FIFO. Retorna `true` se havia um job.
    pub async fn process_next_once(&self) -> Result<bool, String> {
        let Some(job) = self.db.claim_next_job().map_err(|e| e.to_string())? else {
            return Ok(false);
        };

        let user_dirs = self
            .cfg
            .ensure_user_dirs(&job.user_id)
            .map_err(|e| e.to_string())?;
        let entrada_path = user_dirs.entrada.join(&job.filename);

        let result = match job.mocambo_sha256.as_deref() {
            Some(sha) => {
                self.run_mocambo_job_pipeline(&job.user_id, &job.filename, sha, &user_dirs)
                    .await
            }
            None => {
                self.run_local_job_pipeline(&job.user_id, &job.filename, &entrada_path, &user_dirs)
                    .await
            }
        };

        match result {
            Ok(()) => {
                self.db.mark_job_done(job.id).map_err(|e| e.to_string())?;
                tracing::info!(user = %job.user_id, file = %job.filename, "processamento concluído com sucesso");
                self.telemetry.publish(TelemetryEvent::Completed {
                    user_id: job.user_id,
                    filename: job.filename,
                });
                self.telemetry.publish(TelemetryEvent::Idle);
            }
            Err(err_msg) => {
                tracing::error!(
                    job_id = job.id,
                    user = %job.user_id,
                    file = %job.filename,
                    error = %err_msg,
                    "falha no processamento do áudio"
                );
                let next_status = self
                    .db
                    .record_job_failure(job.id, &err_msg)
                    .map_err(|e| e.to_string())?;
                if job.mocambo_sha256.is_none()
                    && next_status == JobStatus::Quarantined
                    && entrada_path.exists()
                {
                    if let Err(q_err) =
                        quarantine_file(&entrada_path, &user_dirs.entrada_erro, &err_msg)
                    {
                        tracing::error!(error = %q_err, "falha ao mover áudio para quarentena");
                    }
                }
                self.telemetry.publish(TelemetryEvent::Failed {
                    user_id: job.user_id,
                    filename: job.filename,
                    error: err_msg,
                });
                self.telemetry.publish(TelemetryEvent::Idle);
            }
        }

        Ok(true)
    }

    async fn run_mocambo_job_pipeline(
        &self,
        user_id: &str,
        filename: &str,
        sha256: &str,
        user_dirs: &crate::infra::config::UserDirs,
    ) -> Result<(), String> {
        let base_url = self
            .cfg
            .mocambo_url
            .as_deref()
            .ok_or_else(|| "GRALHA_MOCAMBO_URL não configurado".to_string())?;
        let token = self
            .cfg
            .internal_api_token
            .as_deref()
            .ok_or_else(|| "GRALHA_INTERNAL_API_TOKEN não configurado".to_string())?;

        let data_dir = self.cfg.base_dir.join("data");
        std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
        let tmp_dir = tempfile::Builder::new()
            .prefix(".mocambo_tmp_")
            .tempdir_in(&data_dir)
            .map_err(|e| format!("falha ao criar diretório temporário: {e}"))?;
        let tmp_audio = tmp_dir.path().join(filename);

        self.publish_stage(user_id, filename, "Baixando áudio do Mocambo", 0);
        let url = format!("{base_url}/api/internal/files/by-hash/{sha256}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|e| format!("falha ao criar cliente HTTP: {e}"))?;
        let resp = client
            .get(&url)
            .bearer_auth(token)
            .header("X-User", user_id)
            .send()
            .await
            .map_err(|e| format!("falha ao requisitar áudio no Mocambo: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "Mocambo retornou HTTP {} para hash {sha256}",
                resp.status()
            ));
        }

        let mut file = tokio::fs::File::create(&tmp_audio)
            .await
            .map_err(|e| format!("falha ao criar arquivo temporário: {e}"))?;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| format!("erro no download do Mocambo: {e}"))?;
            file.write_all(&bytes)
                .await
                .map_err(|e| format!("erro ao gravar temporário: {e}"))?;
        }
        file.flush()
            .await
            .map_err(|e| format!("erro ao finalizar temporário: {e}"))?;
        drop(file);

        self.execute_pipeline_core(user_id, filename, &tmp_audio, user_dirs, Some(sha256))
            .await
    }

    async fn run_local_job_pipeline(
        &self,
        user_id: &str,
        filename: &str,
        entrada_path: &Path,
        user_dirs: &crate::infra::config::UserDirs,
    ) -> Result<(), String> {
        if !wait_until_file_stable(entrada_path, self.stability_interval).await {
            return Err(format!("arquivo '{filename}' indisponível ou instável"));
        }
        self.execute_pipeline_core(user_id, filename, entrada_path, user_dirs, None)
            .await
    }

    async fn execute_pipeline_core(
        &self,
        user_id: &str,
        filename: &str,
        audio_path: &Path,
        user_dirs: &crate::infra::config::UserDirs,
        mocambo_sha256: Option<&str>,
    ) -> Result<(), String> {
        self.publish_stage(user_id, filename, "Decodificando áudio (FFmpeg)", 0);
        let decoded = decode_to_pcm_f32_16k(audio_path)
            .await
            .map_err(|e| e.to_string())?;

        // Etapa 1/3 — Transcrição (executa em spawn_blocking para não travar runtime async)
        let samples_for_asr = decoded.samples.clone();
        let transcriber = Arc::clone(&self.engines.transcriber);
        let telemetry_asr = self.telemetry.clone();
        let uid_asr = user_id.to_string();
        let fname_asr = filename.to_string();
        let mut segments = tokio::task::spawn_blocking(move || {
            let cb = Arc::new(move |pct| {
                telemetry_asr.publish(TelemetryEvent::Processing {
                    user_id: uid_asr.clone(),
                    filename: fname_asr.clone(),
                    stage: "Etapa 1/3: Transcrevendo".to_string(),
                    pct,
                });
            });
            transcriber.transcribe(&samples_for_asr, cb)
        })
        .await
        .map_err(|e| format!("panic no task de transcrição: {e}"))??;

        // Etapa 2/3 — Diarização
        let samples_for_diar = decoded.samples;
        let diarizer = Arc::clone(&self.engines.diarizer);
        let telemetry_diar = self.telemetry.clone();
        let uid_diar = user_id.to_string();
        let fname_diar = filename.to_string();
        let turns = tokio::task::spawn_blocking(move || {
            let cb = Arc::new(move |pct| {
                telemetry_diar.publish(TelemetryEvent::Processing {
                    user_id: uid_diar.clone(),
                    filename: fname_diar.clone(),
                    stage: "Etapa 2/3: Identificando falantes".to_string(),
                    pct,
                });
            });
            diarizer.diarize(&samples_for_diar, cb)
        })
        .await
        .map_err(|e| format!("panic no task de diarização: {e}"))??;

        assign_speakers_by_overlap(&mut segments, &turns);
        if segments.iter().all(|s| s.speaker.is_none()) {
            let dom = dominant_speaker(&segments);
            for seg in &mut segments {
                seg.speaker = Some(dom.clone());
            }
        }
        for seg in &mut segments {
            for w in &mut seg.words {
                w.speaker = seg.speaker.clone();
            }
        }
        let segments = merge_short_segments(segments, 0.8, 220);

        let dominant_label = self
            .db
            .get_user(user_id)
            .map_err(|e| e.to_string())?
            .map(|u| u.dominant_speaker_label)
            .unwrap_or_else(|| self.cfg.default_speaker_label.clone());

        self.publish_stage(user_id, filename, "Exportando e indexando", 85);
        let (final_audio_name, stem) = if mocambo_sha256.is_some() {
            export_transcripts_without_archiving(filename, user_dirs, &segments, &dominant_label)
                .map_err(|e| e.to_string())?
        } else {
            let archived_path =
                export_and_archive(audio_path, user_dirs, &segments, &dominant_label)
                    .map_err(|e| e.to_string())?;
            let final_audio_name = archived_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| filename.to_string());
            let stem = archived_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| final_audio_name.clone());
            (final_audio_name, stem)
        };

        // Etapa 3/3 — Chunking + Embeddings + SQLite
        let chunks = build_chunks(&final_audio_name, &segments, &dominant_label);
        if !chunks.is_empty() {
            let texts: Vec<String> = chunks.iter().map(|c| c.texto.clone()).collect();
            let embedder = Arc::clone(&self.engines.embedder);
            let vectors = tokio::task::spawn_blocking(move || embedder.embed_batch(&texts))
                .await
                .map_err(|e| format!("panic no task de embeddings: {e}"))??;
            let pairs: Vec<_> = chunks.into_iter().zip(vectors).collect();
            self.db
                .upsert_chunks(user_id, &pairs)
                .map_err(|e| e.to_string())?;
        }

        // Resumo pedagógico via Ollama (não falha o job se Ollama estiver offline)
        let plain_text: String = segments
            .iter()
            .map(|s| s.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n");

        let mut has_summary = false;
        if !plain_text.is_empty() {
            self.publish_stage(
                user_id,
                filename,
                "Etapa 3/3: Gerando resumo pedagógico",
                95,
            );
            match self.engines.summarizer.summarize(&stem, &plain_text).await {
                Ok(Some(md_body)) => {
                    let full_md = format!("# Resumo: {stem}\n\n{md_body}\n");
                    atomic_write(
                        &user_dirs.resumos_md.join(format!("{stem}.md")),
                        full_md.as_bytes(),
                    )
                    .map_err(|e| e.to_string())?;
                    has_summary = true;
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(%user_id, %stem, error = %err, "resumo pedagógico ignorado");
                }
            }
        }

        self.db
            .upsert_lesson_with_mocambo(
                user_id,
                &stem,
                &final_audio_name,
                Some(decoded.duration_secs),
                has_summary,
                mocambo_sha256,
            )
            .map_err(|e| e.to_string())?;

        Ok(())
    }

    fn publish_stage(&self, user_id: &str, filename: &str, stage: &str, pct: u8) {
        tracing::info!(%user_id, %filename, %stage, pct, "etapa do pipeline");
        self.telemetry.publish(TelemetryEvent::Processing {
            user_id: user_id.to_string(),
            filename: filename.to_string(),
            stage: stage.to_string(),
            pct,
        });
    }

    /// Loop contínuo de processamento em segundo plano.
    #[must_use]
    pub fn spawn_worker_loop(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                match self.process_next_once().await {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(err) => tracing::error!(error = %err, "erro no loop do worker"),
                }
                tokio::select! {
                    _ = self.queue_notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                }
            }
        })
    }
}
