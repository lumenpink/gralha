# Deploy no `obizero` (Docker + GPU + Caddy + Authelia + LLDAP)

Guia operacional para publicar o `gralha` no servidor `obizero` (`GTX 1050 4 GB VRAM`) atrás do Caddy com SSO via Authelia e montagem WebDAV autenticada via LLDAP.

## 1. Snippet do Caddyfile (`gralha.<dominio>`)

O endpoint WebDAV (`/dav*`) faz *bypass* no Authelia porque clientes nativos de unidade de rede (Windows Explorer, `davfs2`, macOS Finder) utilizam HTTP Basic Auth validado diretamente pelo `gralha` contra o LLDAP.

```caddy
gralha.{$DOMAIN:lohn.in} {
	import vpn_only

	@webdav path /dav /dav/*
	handle @webdav {
		reverse_proxy gralha:7860
	}

	handle {
		import authelia_auth
		reverse_proxy gralha:7860
	}
}
```

## 2. Regra no Authelia (`configuration.yml`)

```yaml
access_control:
  rules:
    - domain:
        - 'gralha.lohn.in'
      resources:
        - '^/dav(/.*)?$'
      policy: bypass
    - domain:
        - 'gralha.lohn.in'
      policy: two_factor
```

## 3. Configuração `config.toml` recomendada (LLDAP read-only + Ollama)

```toml
bind_addr = "0.0.0.0:7860"
ollama_url = "http://host.docker.internal:11434"
ollama_model = "qwen2.5:3b"
ollama_num_ctx = 8192
whisper_variant = "q5_0"
default_speaker_label = "Professora"

[auth]
trusted_proxy_cidrs = ["127.0.0.1/32", "172.16.0.0/12", "10.0.0.0/8", "100.64.0.0/10"]
proxy_user_header = "Remote-User"
proxy_groups_header = "Remote-Groups"
admin_groups = ["admins", "lldap_admin"]
ldap_url = "ldap://ldap:3890"
ldap_base_dn = "dc=lohn,dc=in"
ldap_users_dn = "ou=people"
ldap_bind_dn = "uid=readonly,ou=people,dc=lohn,dc=in"
ldap_bind_password = "TROCAR_SENHA_READONLY"
ldap_cache_ttl_secs = 120
```

## 4. Montagem da Pasta de Ingestão como Drive (WebDAV)

- **Windows:** Mapear unidade de rede para `https://gralha.<dominio>/dav/` usando usuário e senha do LLDAP.
- **Linux (`gio` / Nautilus / KDE):** `davs://gralha.<dominio>/dav/` ou `mount -t davfs`.
