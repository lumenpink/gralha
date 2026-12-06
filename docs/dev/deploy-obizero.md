# Deploy no `obizero` (Docker + GPU + Caddy + Authelia + LLDAP)

Guia operacional para publicar o `gralha` no servidor `obizero` (`GTX 1050 4 GB VRAM`) atrás do Caddy com SSO via Authelia e montagem WebDAV autenticada via `Remote-User` (Authelia forward-auth sobre LLDAP) ou fallback LLDAP direto.

## 1. Política de Tags OCI (SemVer Determinística)

Conforme a diretriz **Lilya 2.3.0 §6.2**, a esteira e o `compose.yaml` **não utilizam** tags mutáveis como `:latest`. A tag da imagem OCI é derivada diretamente do arquivo `VERSION` normalizando `+` para `-`, pois a especificação OCI não aceita o caractere `+` em tags de imagem:

```sh
OCI_TAG=$(tr '+' '-' < VERSION | tr -d '[:space:]')
# Exemplo: 0.1.0-dev.12+20261206.abc1234 -> 0.1.0-dev.12-20261206.abc1234
```

*Decisão registrada para a Natasha:* Optamos pela substituição determinística `+` → `-` em vez de truncar o hash de build, preservando rastreabilidade exata entre o container em execução e o commit correspondente na `gambi.2lp.in`.

## 2. Build da Imagem CUDA + ONNX (`obizero`)

O `Dockerfile` utiliza `debian:trixie-slim` (`contrib non-free non-free-firmware`) com CUDA 12.4 (`nvidia-cuda-toolkit` no builder; `libcudart12`, `libcublas12` e `libcublaslt12` no runtime) e sintaxe BuildKit (`# syntax=docker/dockerfile:1`) com cache persistente isolado (`id=gralha-trixie-target` para `/app/target`, mais registry Cargo, crates git e `ort.pyke.io`), cópia explícita do binário para `/tmp/gralha-bin` e falha ruidosa (`set -eu`).

*Por que `debian:trixie-slim` e não `nvidia/cuda:12.4.1-*-ubuntu22.04` ou `12.6.*-ubuntu24.04` (nota para a Natasha):* o arquivo estático `ort-sys@2.0.0-rc.15` exige glibc >= 2.38 (`__isoc23_strtoll`) e GCC 14 `libstdc++` (ausentes no Ubuntu 22.04), enquanto o driver NVIDIA `550.163.01` do `obizero` tem teto em CUDA 12.4 (sem imagem Ubuntu 24.04 para 12.4 no Docker Hub). O Debian 13 (Trixie) entrega simultaneamente GLIBC 2.41, GCC 14 e CUDA 12.4.1.

*Dependência explícita de `make` (camada dedicada):* a imagem mínima `debian:trixie-slim` não traz `make` (necessário para o gerador `Unix Makefiles` do CMake no `whisper-rs-sys`). Ele é instalado em um `RUN` próprio após o `rustup` justamente para preservar o cache da camada anterior (~6 GB do `nvidia-cuda-toolkit`).

No `obizero` (GTX 1050 Pascal, Compute Capability 6.1), passe `--build-arg CMAKE_CUDA_ARCHITECTURES=61` para compilar os kernels CUDA apenas para Pascal (~3× mais rápido que o padrão portátil `61;75;86`):

```sh
OCI_TAG=$(tr '+' '-' < VERSION | tr -d '[:space:]')
tar -cf - Cargo.toml Cargo.lock VERSION src docs site Dockerfile | \
  DOCKER_BUILDKIT=1 docker build \
    --build-arg GRALHA_FEATURES=whisper-cuda,onnx \
    --build-arg CMAKE_CUDA_ARCHITECTURES=61 \
    -t "gambi.2lp.in/lumen/gralha:${OCI_TAG}" -
```

## 3. Volumes em Produção (`tulipa-infra`)

Para manter os pesos e arquivos operacionais fora do repositório `tulipa-infra` (cobertos por `**/data/` e `**/cache/` no `.gitignore`), a stack monta:

- `./data:/app/data` (SQLite WAL e acervo por usuária — alvo de backup)
- `./cache/models:/app/models` (pesos Whisper GGUF, Silero VAD, ONNX diarização e `fastembed`)
- `./cache/logs:/app/logs` (logs rotativos)

## 4. Snippet do Caddyfile (`gralha.<dominio>`)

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

## 5. Montagem da Pasta de Ingestão (WebDAV)

Veja o passo a passo voltado às usuárias finais em [`docs/user/guia-uso.md`](../user/guia-uso.md).
