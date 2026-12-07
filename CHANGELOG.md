# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Inicialização do repositório em conformidade com o padrão GOST.
- Contrato de versão pública `gralha::VERSION` e flags `--version --json` / `--version --all` na CLI (#3).
- Ingestão por referência SHA-256 (`POST /api/internal/ingest`) e proxy de streaming `Range`/`206` integrados ao Mocambo sem duplicar áudios em disco (#5).

### Fixed
- Precedência de erro (`set -eu`, sem `|| true`), `ARG CMAKE_CUDA_ARCHITECTURES` e cache BuildKit no `Dockerfile` (#4).
- Base do `Dockerfile` migrada para `debian:trixie-slim` com CUDA 12.4 e GLIBC 2.41 para compatibilidade com `ort-sys` e driver R550 (#7).
- Pacote `make` adicionado em camada dedicada na stage `builder` do `Dockerfile` para o gerador `Unix Makefiles` do `whisper-rs-sys` (#8).
- Filtro de eventos `Create | Modify | Remove` no watcher de `entrada/` (`should_trigger_scan`) para evitar loop inotify autodisparado por `Access` durante `scan_entradas_into_queue` (#9).
- Tratamento de `SIGTERM` e `SIGINT` no `serve` via `axum::serve(...).with_graceful_shutdown(...)` e `init: true` no `compose.yaml` (#10).

### Removed
- Servidor WebDAV embutido (`/dav`, `dav-server`) e autenticação LLDAP (`ldap3`, `CachedLdapAuth`, `base64`), centralizando envio no Mocambo e autenticação no Authelia (#6).
