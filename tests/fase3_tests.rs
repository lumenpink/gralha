use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gralha::domain::job::JobStatus;
use gralha::domain::ports::{
    BoxFuture, Diarizer, Embedder, ProgressCallback, Summarizer, Transcriber,
};
use gralha::domain::transcript::{SpeakerTurn, TranscriptSegment};
use gralha::infra::audio::{decode_to_pcm_f32_16k, probe_duration_secs};
use gralha::infra::config::AppConfig;
use gralha::infra::db::Database;
use gralha::infra::telemetry::TelemetryHub;
use gralha::pipeline::export::export_and_archive;
use gralha::pipeline::{PipelineEngines, PipelineWorker};
use tempfile::TempDir;
use tokio::sync::Notify;

fn write_test_wav_16k(path: &Path, seconds: u32) {
    let sample_rate = 16_000u32;
    let num_samples = sample_rate * seconds;
    let data_bytes = num_samples * 2;
    let riff_size = 36 + data_bytes;

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    buf.resize(44 + data_bytes as usize, 0);
    std::fs::write(path, buf).expect("write wav");
}

struct FakeTranscriber {
    fail: bool,
}

impl Transcriber for FakeTranscriber {
    fn transcribe(
        &self,
        samples_16k: &[f32],
        on_progress: ProgressCallback,
    ) -> Result<Vec<TranscriptSegment>, String> {
        if self.fail {
            return Err("erro simulado whisper".to_string());
        }
        assert!(!samples_16k.is_empty());
        on_progress(50);
        on_progress(100);
        Ok(vec![
            TranscriptSegment {
                start: 0.0,
                end: 1.0,
                speaker: None,
                text: "Bem-vindas à aula de história.".to_string(),
                words: Vec::new(),
            },
            TranscriptSegment {
                start: 1.0,
                end: 1.8,
                speaker: None,
                text: "Alguma dúvida?".to_string(),
                words: Vec::new(),
            },
        ])
    }
}

struct FakeDiarizer;
impl Diarizer for FakeDiarizer {
    fn diarize(
        &self,
        _samples_16k: &[f32],
        on_progress: ProgressCallback,
    ) -> Result<Vec<SpeakerTurn>, String> {
        on_progress(100);
        Ok(vec![
            SpeakerTurn {
                start: 0.0,
                end: 1.1,
                speaker: "SPEAKER_00".to_string(),
            },
            SpeakerTurn {
                start: 1.1,
                end: 1.8,
                speaker: "SPEAKER_01".to_string(),
            },
        ])
    }
}

struct FakeEmbedder;
impl Embedder for FakeEmbedder {
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        Ok(texts
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let mut v = vec![0.0_f32; 384];
                v[i % 384] = 1.0;
                v
            })
            .collect())
    }
}

struct FakeSummarizer;
impl Summarizer for FakeSummarizer {
    fn summarize<'a>(
        &'a self,
        lesson_name: &'a str,
        _full_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            Ok(Some(format!(
                "1. **Tema Central da Aula**\nAula {lesson_name}."
            )))
        })
    }
}

#[tokio::test]
async fn audio_decodes_wav_to_16k_f32_mono() {
    let tmp = TempDir::new().expect("tempdir");
    let wav = tmp.path().join("sample.wav");
    write_test_wav_16k(&wav, 2);

    let decoded = decode_to_pcm_f32_16k(&wav).await.expect("decode wav");
    assert!((decoded.duration_secs - 2.0).abs() < 0.2);
    assert!(decoded.samples.len() >= 30_000);
}

#[tokio::test]
async fn audio_probes_reference_107min_fixture_when_present() {
    let fixture = Path::new(".local/fixtures/Seo Alvonir 03 dez.m4a");
    if !fixture.exists() {
        return;
    }
    let dur = probe_duration_secs(fixture).await.expect("ffprobe");
    assert!(dur > 6000.0 && dur < 7000.0, "duração inesperada: {dur}");
}

#[test]
fn export_writes_v1_outputs_and_avoids_archive_collision() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = AppConfig::with_base_dir(tmp.path());
    let dirs = cfg.ensure_user_dirs("alice").expect("dirs");

    let entrada_file = dirs.entrada.join("aula.wav");
    write_test_wav_16k(&entrada_file, 1);
    // Pre-existing file in acervo to force non-colliding rename
    std::fs::write(dirs.acervo_audios.join("aula.wav"), b"existing").expect("existing");

    let segs = vec![TranscriptSegment {
        start: 0.0,
        end: 1.0,
        speaker: Some("SPEAKER_00".to_string()),
        text: "Conteúdo exportado".to_string(),
        words: Vec::new(),
    }];

    let archived = export_and_archive(&entrada_file, &dirs, &segs, "Educadora").expect("export");
    assert!(!entrada_file.exists());
    assert!(archived.exists());
    assert_ne!(archived.file_name().unwrap(), "aula.wav");

    let stem = archived.file_stem().unwrap().to_string_lossy().to_string();
    assert!(dirs.transcricoes_json.join(format!("{stem}.json")).exists());
    let txt =
        std::fs::read_to_string(dirs.transcricoes_txt.join(format!("{stem}.txt"))).expect("txt");
    assert!(txt.contains("Educadora: Conteúdo exportado"));
    assert!(dirs
        .transcricoes_txt
        .join(format!("{stem}_puro.txt"))
        .exists());
}

#[tokio::test]
async fn pipeline_worker_runs_full_flow_and_quarantines_after_3_failures() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = Arc::new(AppConfig::with_base_dir(tmp.path()));
    cfg.ensure_base_dirs().expect("base");
    let dirs = cfg.ensure_user_dirs("alice").expect("alice");
    let db = Arc::new(Database::open(cfg.database_path()).expect("db"));
    db.ensure_user("alice", None, None, "Docente")
        .expect("user");
    let hub = TelemetryHub::new(32);

    // 1. Happy path
    let wav_ok = dirs.entrada.join("aula_ok.wav");
    write_test_wav_16k(&wav_ok, 1);
    let job_ok = db.enqueue_job("alice", "aula_ok.wav").expect("enqueue");

    let engines_ok = PipelineEngines {
        transcriber: Arc::new(FakeTranscriber { fail: false }),
        diarizer: Arc::new(FakeDiarizer),
        embedder: Arc::new(FakeEmbedder),
        summarizer: Arc::new(FakeSummarizer),
    };
    let worker_ok = PipelineWorker::new(
        cfg.clone(),
        db.clone(),
        hub.clone(),
        Arc::new(Notify::new()),
        engines_ok,
        Duration::from_millis(10),
    );
    assert!(worker_ok.process_next_once().await.expect("process ok"));

    let jobs = db.list_jobs().expect("jobs");
    assert_eq!(
        jobs.iter().find(|j| j.id == job_ok).unwrap().status,
        JobStatus::Done
    );
    assert!(dirs.acervo_audios.join("aula_ok.wav").exists());
    assert!(dirs.transcricoes_json.join("aula_ok.json").exists());
    assert!(dirs.resumos_md.join("aula_ok.md").exists());
    let lessons = db.list_lessons_for_user("alice").expect("lessons");
    assert_eq!(lessons.len(), 1);
    assert!(lessons[0].has_summary);

    // 2. Failure quarantine after 3 attempts
    let wav_bad = dirs.entrada.join("aula_bad.wav");
    write_test_wav_16k(&wav_bad, 1);
    let job_bad = db
        .enqueue_job("alice", "aula_bad.wav")
        .expect("enqueue bad");

    let engines_bad = PipelineEngines {
        transcriber: Arc::new(FakeTranscriber { fail: true }),
        diarizer: Arc::new(FakeDiarizer),
        embedder: Arc::new(FakeEmbedder),
        summarizer: Arc::new(FakeSummarizer),
    };
    let worker_bad = PipelineWorker::new(
        cfg,
        db.clone(),
        hub,
        Arc::new(Notify::new()),
        engines_bad,
        Duration::from_millis(10),
    );

    for _ in 0..3 {
        assert!(worker_bad.process_next_once().await.expect("attempt"));
    }

    let jobs_after = db.list_jobs().expect("jobs after");
    assert_eq!(
        jobs_after.iter().find(|j| j.id == job_bad).unwrap().status,
        JobStatus::Quarantined
    );
    assert!(!wav_bad.exists());
    assert!(dirs.entrada_erro.join("aula_bad.wav").exists());
    assert!(dirs.entrada_erro.join("aula_bad.wav.erro.txt").exists());
}
