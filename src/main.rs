use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::{CommandFactory, Parser, Subcommand};
use gralha::domain::ports::{BoxFuture, LdapAuthenticator};
use gralha::infra::auth::{CachedLdapAuth, LdapReadOnlyAuthenticator};
use gralha::infra::config::AppConfig;
use gralha::infra::db::Database;
use gralha::infra::downloader::{default_model_specs, download_resilient, DownloadOptions};
use gralha::infra::log_buffer::{LogBuffer, LogBufferLayer};
use gralha::infra::telemetry::TelemetryHub;
use gralha::pipeline::diarize::default_diarizer;
use gralha::pipeline::index::{default_embedder, import_v1_archive, reindex_user_lessons};
use gralha::pipeline::summarize::{summarize_lesson_on_disk, OllamaSummarizer};
use gralha::pipeline::transcribe::default_transcriber;
use gralha::pipeline::watcher::spawn_entrada_watcher;
use gralha::pipeline::{PipelineEngines, PipelineWorker};
use gralha::web::api::ApiState;
use gralha::web::build_app_router;
use tokio::sync::Notify;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

const VERSION_STR: &str = include_str!("../VERSION");

#[derive(Debug, Parser)]
#[command(
    name = "gralha",
    disable_version_flag = true,
    about = "Estação multiusuária de transcrição, diarização, busca semântica e resumo de aulas com ingestão WebDAV"
)]
struct Cli {
    /// Diretório raiz de dados e modelos (padrão: diretório atual)
    #[arg(long, default_value = ".")]
    base_dir: PathBuf,

    /// Exibe a versão do binário (combine com --all ou --json)
    #[arg(short = 'V', long = "version")]
    version: bool,

    /// Emite diagnóstico de versão em formato JSON estruturado (usar com --version)
    #[arg(long = "json")]
    json: bool,

    /// Lista submódulos e motores habilitados na árvore de versões (usar com --version)
    #[arg(long = "all")]
    all: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

fn enabled_features() -> Vec<&'static str> {
    let mut feats = Vec::new();
    if cfg!(feature = "whisper-cpu") {
        feats.push("whisper-cpu");
    }
    if cfg!(feature = "whisper-cuda") {
        feats.push("whisper-cuda");
    }
    if cfg!(feature = "onnx") {
        feats.push("onnx");
    }
    feats
}

fn version_components() -> Vec<(&'static str, &'static str)> {
    let mut comps = vec![
        ("axum", "0.8"),
        ("tokio", "1"),
        ("rusqlite", "0.35"),
        ("dav-server", "0.12"),
    ];
    if cfg!(feature = "whisper-cpu") {
        comps.push(("whisper-rs", "0.16"));
    }
    if cfg!(feature = "onnx") {
        comps.push(("ort", "2.0.0-rc.15"));
        comps.push(("fastembed", "7.8"));
    }
    comps
}

fn print_version_output(json: bool, all: bool) -> Result<(), Box<dyn std::error::Error>> {
    let ver = VERSION_STR.trim();
    let feats = enabled_features();
    let comps = version_components();

    if json {
        let components_json: Vec<serde_json::Value> = comps
            .iter()
            .map(|(name, version)| serde_json::json!({ "name": name, "version": version }))
            .collect();
        let payload = serde_json::json!({
            "name": "gralha",
            "version": ver,
            "pkg_version": gralha::VERSION,
            "features": feats,
            "components": components_json,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else if all {
        println!("gralha {ver}");
        println!(
            "features: {}",
            if feats.is_empty() {
                "none".to_string()
            } else {
                feats.join(", ")
            }
        );
        for (name, version) in comps {
            println!("  {name} {version}");
        }
    } else {
        println!("gralha {ver}");
    }

    Ok(())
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

struct UnconfiguredLdap;
impl LdapAuthenticator for UnconfiguredLdap {
    fn authenticate<'a>(
        &'a self,
        _login: &'a str,
        _password: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Err("LDAP não configurado em [auth]".to_string()) })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    if cli.version {
        return print_version_output(cli.json, cli.all);
    }
    let Some(command) = cli.command else {
        Cli::command().print_help()?;
        println!();
        std::process::exit(2);
    };

    let log_buffer = LogBuffer::new(500);
    tracing_subscriber::registry()
        .with(EnvFilter::from_default_env().add_directive("gralha=info".parse()?))
        .with(tracing_subscriber::fmt::layer())
        .with(LogBufferLayer::new(log_buffer.clone()))
        .init();

    let cfg = Arc::new(AppConfig::load(&cli.base_dir)?);
    cfg.ensure_base_dirs()?;

    match command {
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
            let db = Arc::new(Database::open(cfg.database_path())?);
            let recovered = db.recover_interrupted_jobs()?;
            if recovered > 0 {
                tracing::info!(recovered, "jobs interrompidos devolvidos para a fila");
            }

            let telemetry = TelemetryHub::new(128);
            let queue_notify = Arc::new(Notify::new());
            let whisper_model = cfg
                .models_dir()
                .join("whisper")
                .join(cfg.whisper_variant.filename());
            let embedder = default_embedder(&cfg.models_dir().join("embeddings"));
            let summarizer = Arc::new(OllamaSummarizer::new(
                cfg.ollama_url.clone(),
                cfg.ollama_model.clone(),
                cfg.ollama_num_ctx,
            ));

            let engines = PipelineEngines {
                transcriber: default_transcriber(
                    whisper_model,
                    Some(cfg.vad_model_path()),
                    cfg.whisper_beam_size,
                ),
                diarizer: default_diarizer(&cfg.models_dir().join("diarization")),
                embedder: Arc::clone(&embedder),
                summarizer: Arc::clone(&summarizer) as Arc<dyn gralha::domain::ports::Summarizer>,
            };

            let worker = PipelineWorker::new(
                Arc::clone(&cfg),
                Arc::clone(&db),
                telemetry.clone(),
                Arc::clone(&queue_notify),
                engines,
                Duration::from_secs(2),
            );
            let _worker_handle = worker.spawn_worker_loop();
            let _watcher_handle =
                spawn_entrada_watcher(Arc::clone(&cfg), Arc::clone(&db), Arc::clone(&queue_notify));

            let ldap_backend: Arc<dyn LdapAuthenticator> =
                match LdapReadOnlyAuthenticator::from_config(&cfg.auth) {
                    Some(ldap) => Arc::new(ldap),
                    None => {
                        tracing::warn!("LDAP não configurado; autenticação WebDAV /dav retornará 502 até configurar [auth]");
                        Arc::new(UnconfiguredLdap)
                    }
                };
            let ldap_cache = Arc::new(CachedLdapAuth::new(
                ldap_backend,
                Duration::from_secs(cfg.auth.ldap_cache_ttl_secs),
            ));

            let http_client = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());
            let api_state = ApiState {
                cfg: Arc::clone(&cfg),
                db,
                telemetry,
                embedder,
                summarizer,
                log_buffer,
                queue_notify: Arc::clone(&queue_notify),
                http_client,
            };
            let app = build_app_router(api_state, ldap_cache, queue_notify);

            let listener = tokio::net::TcpListener::bind(&cfg.bind_addr).await?;
            tracing::info!(bind = %cfg.bind_addr, "gralha em execução (Web UI + WebDAV /dav + Worker GPU)");
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await?;
        }
        Commands::Summarize { user, stem } => {
            let db = Database::open(cfg.database_path())?;
            let summarizer = OllamaSummarizer::new(
                cfg.ollama_url.clone(),
                cfg.ollama_model.clone(),
                cfg.ollama_num_ctx,
            );
            match summarize_lesson_on_disk(&cfg, &db, &summarizer, &user, &stem).await? {
                Some(path) => println!("Resumo salvo em {}", path.display()),
                None => {
                    println!("Ollama indisponível ou transcrição vazia; nenhum resumo gravado.")
                }
            }
        }
        Commands::Reindex { user } => {
            let db = Database::open(cfg.database_path())?;
            let embedder = default_embedder(&cfg.models_dir().join("embeddings"));
            let users = match user {
                Some(u) => vec![u],
                None => db.list_user_ids()?,
            };
            let mut total = 0usize;
            for uid in users {
                total += reindex_user_lessons(&cfg, &db, embedder.as_ref(), &uid)?;
            }
            println!("Reindexadas {total} aulas no SQLite.");
        }
        Commands::ImportV1 { user, from } => {
            let db = Database::open(cfg.database_path())?;
            let embedder = default_embedder(&cfg.models_dir().join("embeddings"));
            let imported = import_v1_archive(&cfg, &db, embedder.as_ref(), &user, &from)?;
            println!("Importadas e indexadas {imported} aulas para '{user}'.");
        }
    }

    Ok(())
}
