use std::net::IpAddr;

use axum::http::HeaderMap;
use ipnet::IpNet;
use thiserror::Error;

use crate::domain::user::Username;
use crate::infra::config::AuthConfig;

/// Erros de autenticação na Web UI e API REST.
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
