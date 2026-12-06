# Deploy no `obizero` (Docker + GPU + Caddy + Authelia + LLDAP)

Guia operacional para publicar o `gralha` no servidor `obizero` (`GTX 1050 4 GB VRAM`) atrás do Caddy com SSO via Authelia e montagem WebDAV autenticada via `Remote-User` (Authelia forward-auth sobre LLDAP) ou fallback LLDAP direto.

## 1. Snippet do Caddyfile (`gralha.<dominio>`)

Segue o padrão de `mocambo.{$DOMAIN:lohn.in}`: clientes WebDAV nativos recebem `401 Basic` quando sem `Authorization` e, ao enviarem Basic Auth, o Authelia (`aaa:9091`) valida no LLDAP e injeta `Remote-User` para o `gralha`.

```caddy
gralha.{$DOMAIN:lohn.in} {
	import vpn_only

	handle /healthz {
		reverse_proxy gralha:7860
	}

	@dav_unauth {
		path /dav*
		not header Authorization *
		not header Cookie *authelia_session*
	}
	handle @dav_unauth {
		header WWW-Authenticate `Basic realm="Gralha WebDAV"`
		respond "Unauthorized" 401
	}

	handle {
		forward_auth aaa:9091 {
			uri /api/authz/forward-auth
			copy_headers Remote-User Remote-Groups Remote-Name Remote-Email
		}
		reverse_proxy gralha:7860
	}

	handle_errors {
		@browser {
			expression `{err.status_code} == 401`
			not path /dav*
			not header Authorization *
		}
		redir @browser https://auth.{labels.1}.{labels.0}/?rd={scheme}://{host}{uri}
	}
}
```

## 2. Montagem da Pasta de Ingestão como Drive (WebDAV)

- **Windows:** Explorador de Arquivos → Mapear unidade de rede → `https://gralha.<dominio>/dav/` usando usuário e senha do LLDAP.
- **Linux (`gio` / Nautilus / Dolphin):** `davs://gralha.<dominio>/dav/` ou `mount -t davfs`.
