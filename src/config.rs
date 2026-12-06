use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Erros de carregamento e validação da configuração do Gralha.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("nome de usuária inválido: '{0}'")]
    InvalidUsername(String),
    #[error("falha de I/O ao criar diretórios: {0}")]
    Io(#[from] std::io::Error),
    #[error("falha ao interpretar config.toml: {0}")]
    Toml(#[from] toml::de::Error),
}

/// Variante quantizada do modelo Whisper GGUF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhisperVariant {
    Q8_0,
    Q5_0,
}

impl WhisperVariant {
    /// Seleciona automaticamente a quantização ideal conforme VRAM disponível.
    #[must_use]
    pub fn from_vram_gb(vram_gb: f32) -> Self {
        if vram_gb <= 4.5 {
            Self::Q5_0
        } else {
            Self::Q8_0
        }
    }

    /// Nome canônico do arquivo GGUF esperado em `models/whisper/`.
    #[must_use]
    pub fn filename(self) -> &'static str {
        match self {
            Self::Q8_0 => "ggml-large-v3-turbo-q8_0.bin",
            Self::Q5_0 => "ggml-large-v3-turbo-q5_0.bin",
        }
    }
}

/// Configuração de autenticação multiusuário (Authelia + LDAP para WebDAV).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    pub trusted_proxy_headers: bool,
    pub proxy_user_header: String,
    pub ldap_url: Option<String>,
    pub ldap_base_dn: Option<String>,
    pub ldap_bind_template: Option<String>,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            trusted_proxy_headers: true,
            proxy_user_header: "Remote-User".to_string(),
            ldap_url: None,
            ldap_base_dn: None,
            ldap_bind_template: None,
        }
    }
}

/// Diretórios isolados pertencentes a uma usuária específica.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDirs {
    pub root: PathBuf,
    pub entrada: PathBuf,
    pub entrada_erro: PathBuf,
    pub acervo_audios: PathBuf,
    pub transcricoes_json: PathBuf,
    pub transcricoes_txt: PathBuf,
    pub resumos_md: PathBuf,
}

/// Configuração principal do Gralha.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub base_dir: PathBuf,
    pub bind_addr: String,
    pub ollama_url: String,
    pub ollama_model: String,
    pub ollama_num_ctx: usize,
    pub whisper_variant: WhisperVariant,
    pub auth: AuthConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            base_dir: PathBuf::from("."),
            bind_addr: "0.0.0.0:7860".to_string(),
            ollama_url: "http://127.0.0.1:11434".to_string(),
            ollama_model: "qwen2.5:3b".to_string(),
            ollama_num_ctx: 8192,
            whisper_variant: WhisperVariant::Q5_0,
            auth: AuthConfig::default(),
        }
    }
}

impl AppConfig {
    /// Cria uma configuração padrão apontando para `base_dir`.
    #[must_use]
    pub fn with_base_dir(base_dir: impl AsRef<Path>) -> Self {
        Self {
            base_dir: base_dir.as_ref().to_path_buf(),
            ..Self::default()
        }
    }

    /// Carrega `config.toml` se existir e aplica overrides de variáveis `GRALHA_*`.
    pub fn load(base_dir: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let base = base_dir.as_ref();
        let cfg_path = base.join("config.toml");
        let mut cfg = if cfg_path.exists() {
            let raw = std::fs::read_to_string(&cfg_path)?;
            toml::from_str::<Self>(&raw)?
        } else {
            Self::with_base_dir(base)
        };
        if cfg.base_dir == Path::new(".") {
            cfg.base_dir = base.to_path_buf();
        }
        cfg.apply_env_overrides();
        Ok(cfg)
    }

    fn apply_env_overrides(&mut self) {
        if let Ok(v) = std::env::var("GRALHA_BIND_ADDR") {
            self.bind_addr = v;
        }
        if let Ok(v) = std::env::var("GRALHA_OLLAMA_URL") {
            self.ollama_url = v;
        }
        if let Ok(v) = std::env::var("GRALHA_OLLAMA_MODEL") {
            self.ollama_model = v;
        }
        if let Ok(v) = std::env::var("GRALHA_OLLAMA_CTX") {
            if let Ok(ctx) = v.parse::<usize>() {
                self.ollama_num_ctx = ctx;
            }
        }
        if let Ok(v) = std::env::var("GRALHA_LDAP_URL") {
            self.auth.ldap_url = Some(v);
        }
    }

    /// Caminho da pasta compartilhada de modelos.
    #[must_use]
    pub fn models_dir(&self) -> PathBuf {
        self.base_dir.join("models")
    }

    /// Caminho do banco SQLite único.
    #[must_use]
    pub fn database_path(&self) -> PathBuf {
        self.base_dir.join("data").join("gralha.sqlite")
    }

    /// Garante a criação dos diretórios globais compartilhados.
    pub fn ensure_base_dirs(&self) -> Result<(), ConfigError> {
        let dirs = [
            self.base_dir.join("data"),
            self.base_dir.join("data").join("users"),
            self.models_dir().join("whisper"),
            self.models_dir().join("diarization"),
            self.models_dir().join("embeddings"),
            self.base_dir.join("logs"),
        ];
        for dir in dirs {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// Garante a criação da árvore isolada de uma usuária após validar o identificador.
    pub fn ensure_user_dirs(&self, username: &str) -> Result<UserDirs, ConfigError> {
        validate_username(username)?;
        let root = self.base_dir.join("data").join("users").join(username);
        let dirs = UserDirs {
            entrada: root.join("entrada"),
            entrada_erro: root.join("entrada_erro"),
            acervo_audios: root.join("acervo_audios"),
            transcricoes_json: root.join("transcricoes_json"),
            transcricoes_txt: root.join("transcricoes_txt"),
            resumos_md: root.join("resumos_md"),
            root,
        };
        for p in [
            &dirs.entrada,
            &dirs.entrada_erro,
            &dirs.acervo_audios,
            &dirs.transcricoes_json,
            &dirs.transcricoes_txt,
            &dirs.resumos_md,
        ] {
            std::fs::create_dir_all(p)?;
        }
        Ok(dirs)
    }
}

/// Bloqueia path traversal e caracteres inválidos em nomes de usuária.
fn validate_username(username: &str) -> Result<(), ConfigError> {
    let valid = !username.is_empty()
        && username.len() <= 64
        && username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !username.starts_with('.')
        && !username.contains("..");
    if !valid {
        return Err(ConfigError::InvalidUsername(username.to_string()));
    }
    Ok(())
}
