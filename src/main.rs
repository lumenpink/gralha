use std::path::PathBuf;

use clap::{Parser, Subcommand};
use gralha::infra::config::AppConfig;
use gralha::infra::downloader::{default_model_specs, download_resilient, DownloadOptions};
use gralha::infra::telemetry::TelemetryHub;
use tracing_subscriber::EnvFilter;

const VERSION_STR: &str = include_str!("../VERSION");

#[derive(Debug, Parser)]
#[command(
    name = "gralha",
    version = VERSION_STR.trim(),
    about = "Estação multiusuária de transcrição, diarização, busca semântica e resumo de aulas com ingestão WebDAV"
)]
struct Cli {
    /// Diretório raiz de dados e modelos (padrão: diretório atual)
    #[arg(long, default_value = ".")]
    base_dir: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Inicia o servidor web, endpoint WebDAV e worker de ingestão
    Serve,
    /// Baixa e verifica os modelos locais (Whisper GGUF, diarização e embeddings ONNX)
    DownloadModels,
    /// Gera ou regenera o resumo pedagógico de uma aula específica
    Summarize {
        /// Nome da usuária dona da aula
        #[arg(long)]
        user: String,
        /// Nome base (stem) do arquivo de aula
        stem: String,
    },
    /// Reindexa transcrições JSON existentes no banco vetorial SQLite
    Reindex {
        /// Nome opcional da usuária (se omitido, reindexa todas)
        #[arg(long)]
        user: Option<String>,
    },
    /// Importa um acervo existente da v1 (estacao_aulas) para uma usuária
    ImportV1 {
        /// Nome da usuária destino
        #[arg(long)]
        user: String,
        /// Caminho do diretório raiz da v1
        #[arg(long)]
        from: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("gralha=info".parse()?))
        .init();

    let cli = Cli::parse();
    let cfg = AppConfig::load(&cli.base_dir)?;
    cfg.ensure_base_dirs()?;

    match cli.command {
        Commands::DownloadModels => {
            let hub = TelemetryHub::new(64);
            let specs = default_model_specs(&cfg.models_dir(), cfg.whisper_variant);
            let opts = DownloadOptions::default();
            for spec in &specs {
                tracing::info!(model = %spec.name, dest = %spec.dest_path.display(), "verificando/baixando modelo");
                download_resilient(spec, &opts, Some(&hub)).await?;
            }
            println!(
                "Modelos verificados e prontos em {}",
                cfg.models_dir().display()
            );
        }
        Commands::Serve => {
            tracing::info!(bind = %cfg.bind_addr, "gralha pronto (servidor Web/WebDAV será conectado na Fase 5)");
        }
        Commands::Summarize { user, stem } => {
            let _ = cfg.ensure_user_dirs(&user)?;
            tracing::info!(%user, %stem, "resumo sob demanda será conectado na Fase 4");
        }
        Commands::Reindex { user } => {
            if let Some(u) = &user {
                let _ = cfg.ensure_user_dirs(u)?;
            }
            tracing::info!(?user, "reindexação vetorial será conectada na Fase 4");
        }
        Commands::ImportV1 { user, from } => {
            let _ = cfg.ensure_user_dirs(&user)?;
            tracing::info!(%user, from = %from.display(), "importação v1 será conectada na Fase 4");
        }
    }

    Ok(())
}
