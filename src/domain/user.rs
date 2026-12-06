use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Erros de validação de entidades de usuária.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum UserDomainError {
    #[error("nome de usuária inválido: '{0}'")]
    InvalidUsername(String),
    #[error("rótulo de falante dominante não pode ser vazio")]
    EmptySpeakerLabel,
}

/// Identificador validado de usuária (seguro contra path traversal).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Username(String);

impl Username {
    /// Valida e normaliza um identificador de usuária.
    pub fn parse(raw: &str) -> Result<Self, UserDomainError> {
        let trimmed = raw.trim();
        let valid = !trimmed.is_empty()
            && trimmed.len() <= 64
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            && !trimmed.starts_with('.')
            && !trimmed.contains("..");
        if !valid {
            return Err(UserDomainError::InvalidUsername(raw.to_string()));
        }
        Ok(Self(trimmed.to_string()))
    }

    /// Retorna o identificador como fatia de texto.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Preferências personalizáveis por usuária.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPreferences {
    pub dominant_speaker_label: String,
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            dominant_speaker_label: "Professora".to_string(),
        }
    }
}

impl UserPreferences {
    /// Valida e cria preferências com rótulo customizado para o falante dominante.
    pub fn with_speaker_label(label: &str) -> Result<Self, UserDomainError> {
        let clean = label.trim();
        if clean.is_empty() || clean.len() > 64 {
            return Err(UserDomainError::EmptySpeakerLabel);
        }
        Ok(Self {
            dominant_speaker_label: clean.to_string(),
        })
    }
}
