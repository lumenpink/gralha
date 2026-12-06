# Deploy no `obizero` (Docker + GPU + Caddy + Authelia + Mocambo)

Guia operacional para publicar o `gralha` no servidor `obizero` (`GTX 1050 4 GB VRAM`) atrás do Caddy com SSO via Authelia (`authelia_auth`) e ingestão por referência integrada ao `mocambo`.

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

Com o WebDAV centralizado no `mocambo` (`#6`), o bloco do `gralha` no Caddy usa diretamente `import authelia_auth`, sem desafio Basic nem bypass em `/dav`:

```caddy
gralha.{$DOMAIN:lohn.in} {
	import vpn_only

	handle /healthz {
		reverse_proxy gralha:7860
	}

	handle {
		import authelia_auth
		reverse_proxy gralha:7860
	}
}
```

## 5. Variáveis de Integração com o Mocambo

No `compose.yaml` (rede `public_net`), configure:
- `GRALHA_MOCAMBO_URL=http://mocambo:8080`
- `GRALHA_INTERNAL_API_TOKEN` (mesmo token compartilhado com o `mocambo`).

Veja o guia de uso para usuárias finais em [`docs/user/guia-uso.md`](../user/guia-uso.md).
