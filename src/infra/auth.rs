use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use base64::Engine as _;
use ipnet::IpNet;
use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::domain::ports::{BoxFuture, LdapAuthenticator};
use crate::domain::user::Username;
use crate::infra::config::AuthConfig;

/// Erros de autenticação na Web UI e no endpoint WebDAV.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("cabeçalho de proxy rejeitado: IP de origem não pertence a trusted_proxy_cidrs")]
    UntrustedProxy,
    #[error("usuária não autenticada")]
    Unauthenticated,
    #[error("nome de usuária inválido no cabeçalho de autenticação")]
    InvalidUsername,
}

/// Usuária autenticada na requisição HTTP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedUser {
    pub username: String,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub groups: Vec<String>,
    pub is_admin: bool,
}

/// Extrai e valida a usuária a partir dos headers do Authelia/Caddy (com guarda de CIDR) ou fallback dev.
pub fn extract_web_user(
    cfg: &AuthConfig,
    peer_ip: IpAddr,
    headers: &HeaderMap,
) -> Result<AuthenticatedUser, AuthError> {
    let header_user = header_str(headers, &cfg.proxy_user_header);
    let ip_is_trusted = is_ip_in_cidrs(peer_ip, &cfg.trusted_proxy_cidrs);

    if let Some(raw_user) = header_user {
        if !ip_is_trusted {
            return Err(AuthError::UntrustedProxy);
        }
        let valid = Username::parse(raw_user).map_err(|_| AuthError::InvalidUsername)?;
        let groups = header_str(headers, &cfg.proxy_groups_header)
            .map(parse_groups)
            .unwrap_or_default();
        let is_admin = groups.iter().any(|g| {
            cfg.admin_groups
                .iter()
                .any(|admin| admin.eq_ignore_ascii_case(g))
        });
        return Ok(AuthenticatedUser {
            username: valid.as_str().to_string(),
            display_name: header_str(headers, &cfg.proxy_name_header).map(str::to_string),
            email: header_str(headers, &cfg.proxy_email_header).map(str::to_string),
            groups,
            is_admin,
        });
    }

    if let Some(dev_user) = cfg.dev_default_user.as_deref() {
        let valid = Username::parse(dev_user).map_err(|_| AuthError::InvalidUsername)?;
        return Ok(AuthenticatedUser {
            username: valid.as_str().to_string(),
            display_name: Some(valid.as_str().to_string()),
            email: None,
            groups: Vec::new(),
            is_admin: true,
        });
    }

    Err(AuthError::Unauthenticated)
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_groups(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn is_ip_in_cidrs(ip: IpAddr, cidrs: &[String]) -> bool {
    cidrs.iter().any(|raw| {
        raw.parse::<IpNet>()
            .map(|net| net.contains(&ip))
            .unwrap_or(false)
    })
}

/// Interpreta cabeçalho `Authorization: Basic <base64>`.
#[must_use]
pub fn parse_basic_auth(header_value: &str) -> Option<(String, String)> {
    let encoded = header_value.strip_prefix("Basic ")?.trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    let (user, pass) = decoded.split_once(':')?;
    if user.is_empty() || pass.is_empty() {
        return None;
    }
    Some((user.to_string(), pass.to_string()))
}

/// Escapa caracteres especiais em filtros LDAP conforme RFC 4515.
#[must_use]
pub fn escape_ldap_filter(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\5c"),
            '*' => out.push_str("\\2a"),
            '(' => out.push_str("\\28"),
            ')' => out.push_str("\\29"),
            '\0' => out.push_str("\\00"),
            _ => out.push(ch),
        }
    }
    out
}

/// Autenticador WebDAV via conta de busca read-only no LLDAP.
pub struct LdapReadOnlyAuthenticator {
    url: String,
    base_dn: String,
    users_dn: String,
    bind_dn: String,
    bind_password: String,
    required_group: Option<String>,
}

impl LdapReadOnlyAuthenticator {
    /// Constrói o autenticador se todas as configurações obrigatórias de LDAP estiverem presentes.
    #[must_use]
    pub fn from_config(cfg: &AuthConfig) -> Option<Self> {
        Some(Self {
            url: cfg.ldap_url.clone()?,
            base_dn: cfg.ldap_base_dn.clone()?,
            users_dn: cfg.ldap_users_dn.clone(),
            bind_dn: cfg.ldap_bind_dn.clone()?,
            bind_password: cfg.ldap_bind_password.clone()?,
            required_group: cfg.ldap_required_group.clone(),
        })
    }
}

impl LdapAuthenticator for LdapReadOnlyAuthenticator {
    fn authenticate<'a>(
        &'a self,
        login: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            let settings = LdapConnSettings::new().set_conn_timeout(Duration::from_secs(5));
            let (conn, mut ldap) = LdapConnAsync::with_settings(settings, &self.url)
                .await
                .map_err(|e| format!("falha ao conectar ao LDAP '{}': {e}", self.url))?;
            ldap3::drive!(conn);

            ldap.simple_bind(&self.bind_dn, &self.bind_password)
                .await
                .map_err(|e| format!("falha no bind da conta read-only LDAP: {e}"))?
                .success()
                .map_err(|e| format!("credenciais da conta read-only LDAP inválidas: {e}"))?;

            let search_base = if self.users_dn.is_empty() {
                self.base_dn.clone()
            } else {
                format!("{},{}", self.users_dn, self.base_dn)
            };
            let escaped = escape_ldap_filter(login.trim());
            let filter = format!("(|(uid={escaped})(mail={escaped}))");

            let (entries, _res) = ldap
                .search(
                    &search_base,
                    Scope::Subtree,
                    &filter,
                    vec!["uid", "memberOf"],
                )
                .await
                .map_err(|e| format!("falha na busca LDAP: {e}"))?
                .success()
                .map_err(|e| format!("busca LDAP retornou erro: {e}"))?;

            let Some(raw_entry) = entries.into_iter().next() else {
                let _ = ldap.unbind().await;
                return Ok(None);
            };
            let entry = SearchEntry::construct(raw_entry);
            let user_dn = entry.dn.clone();
            let canonical_uid = entry
                .attrs
                .get("uid")
                .and_then(|vals| vals.first())
                .cloned()
                .unwrap_or_else(|| login.trim().to_string());

            if let Some(req_group) = &self.required_group {
                let in_group = entry
                    .attrs
                    .get("memberOf")
                    .map(|groups| {
                        groups.iter().any(|g| {
                            g.eq_ignore_ascii_case(req_group)
                                || g.to_ascii_lowercase()
                                    .contains(&format!("cn={}", req_group.to_ascii_lowercase()))
                        })
                    })
                    .unwrap_or(false);
                if !in_group {
                    let _ = ldap.unbind().await;
                    return Ok(None);
                }
            }

            let bind_ok = ldap
                .simple_bind(&user_dn, password)
                .await
                .map_err(|e| format!("erro no bind da usuária LDAP: {e}"))?
                .success()
                .is_ok();

            let _ = ldap.unbind().await;

            if !bind_ok {
                return Ok(None);
            }
            let valid = Username::parse(&canonical_uid).map_err(|e| e.to_string())?;
            Ok(Some(valid.as_str().to_string()))
        })
    }
}

/// Cache TTL em memória para reduzir pressão no LLDAP durante montagem WebDAV.
pub struct CachedLdapAuth {
    inner: Arc<dyn LdapAuthenticator>,
    ttl: Duration,
    salt: [u8; 32],
    entries: Mutex<HashMap<[u8; 32], (String, Instant)>>,
}

impl CachedLdapAuth {
    /// Cria o cache envolvendo `inner` com expiração `ttl`.
    #[must_use]
    pub fn new(inner: Arc<dyn LdapAuthenticator>, ttl: Duration) -> Self {
        let mut salt = [0u8; 32];
        let s1 = RandomState::new().hash_one(std::process::id());
        let s2 = RandomState::new().hash_one(Instant::now());
        salt[..8].copy_from_slice(&s1.to_le_bytes());
        salt[8..16].copy_from_slice(&s2.to_le_bytes());
        Self {
            inner,
            ttl,
            salt,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn cache_key(&self, login: &str, password: &str) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.salt);
        hasher.update(login.as_bytes());
        hasher.update([0u8]);
        hasher.update(password.as_bytes());
        hasher.finalize().into()
    }

    /// Autentica via cache TTL ou delega ao backend LDAP.
    pub async fn authenticate(
        &self,
        login: &str,
        password: &str,
    ) -> Result<Option<String>, String> {
        let key = self.cache_key(login, password);
        if self.ttl > Duration::ZERO {
            if let Ok(mut guard) = self.entries.lock() {
                if let Some((uid, expires_at)) = guard.get(&key) {
                    if Instant::now() < *expires_at {
                        return Ok(Some(uid.clone()));
                    }
                    guard.remove(&key);
                }
            }
        }

        let res = self.inner.authenticate(login, password).await?;
        if let Some(ref uid) = res {
            if self.ttl > Duration::ZERO {
                if let Ok(mut guard) = self.entries.lock() {
                    guard.insert(key, (uid.clone(), Instant::now() + self.ttl));
                }
            }
        }
        Ok(res)
    }
}
