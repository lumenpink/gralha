# SPEC.md — Especificação Arquitetural do `gralha`

> Documento de especificação técnica do projeto **gralha**, sucessor em Rust da **Estação de Aulas** (`estacao_aulas/ROADMAP_RS.md`), ampliado com **isolamento multiusuário**, **autenticação integrada ao Authelia**, **ingestão por referência via Mocambo** e **conformidade GOST 3.1.0 / GOSPLAN 1.1.0 / Kollontai 2.3.0 / Lilya 2.3.0**.

Manual voltado às usuárias finais em [`docs/user/guia-uso.md`](docs/user/guia-uso.md); guia operacional de produção em [`docs/dev/deploy-obizero.md`](docs/dev/deploy-obizero.md).

---

## 1. Visão Geral

O `gralha` é um binário único em Rust (`gralha`) que unifica:
1. **Servidor Web (`axum`):** SPA embutida com **player global persistente na barra inferior** (não interrompe o áudio ao navegar entre abas), API REST, ingestão interna (`POST /api/internal/ingest`) e streaming `HTTP 206 Partial Content` (proxy para Mocambo ou fallback local).
2. **Worker de Processamento Sequencial:** Fila única global persistida em SQLite para GPU (4–8 GB VRAM), download temporário via Mocambo (`by-hash`), decodificação `ffmpeg`, transcrição (`whisper-rs` CUDA/CPU), diarização (`ort` ONNX), indexação semântica (`fastembed` + SQLite) e resumo pedagógico (Ollama `qwen2.5:3b`, `keep_alive: 0`).
3. **Watcher Local (`notify`):** Mantido sobre `entrada/` como fallback local hermético.
4. **Baixador Resiliente (`reqwest` + `Range` + `sha2`):** Download retomável com detecção de travamento (*stall timeout* 30s / `< 10 KB/s`) e manifesto `.verified.json`.

---

## 2. Árvore de Decisões Arquiteturais (e Alternativas Descartadas)

### 2.1. Banco Vetorial e Fila: SQLite Único (`rusqlite` `bundled`)
* **Decisão Adotada:** Um único banco `data/gralha.sqlite` com tabelas `users`, `jobs`, `lessons` e `chunks` (vetores `f32[384]` normalizados em L2 armazenados em `BLOB`, busca por produto escalar em Rust filtrada por `WHERE user_id = ?`).
* **Alternativas Descartadas:**
  * *Um `.sqlite` por usuária:* Descartada por multiplicar handles de conexão, complicar backups e dificultar migrações.
  * *Extensão C externa `sqlite-vec`:* Descartada para evitar atritos de compilação cruzada e ABI; o scan em Rust sobre vetores `f32[384]` leva `< 5 ms` para dezenas de milhares de chunks por usuária.
  * *Fila e tentativas de erro apenas em RAM (como na v1):* Descartada porque quedas de container perderiam o estado de jobs em andamento e resetariam contadores de quarentena.

### 2.2. Autenticação: Authelia (`Remote-User`) com Guarda de Proxy Confiável (`#6`)
* **Web UI / API REST:** O proxy reverso Caddy com `(authelia_auth)` injeta `Remote-User`, `Remote-Groups`, `Remote-Name` e `Remote-Email`. O `gralha` **só aceita** esses cabeçalhos quando o IP de origem pertence a `trusted_proxy_cidrs` (prevenindo spoofing na LAN). Em desenvolvimento local, pode-se configurar explicitamente `GRALHA_DEV_DEFAULT_USER`.
* **Remoção do WebDAV embutido e LLDAP (`#6`):** Com a ingestão centralizada na pasta `Gralha/` do `mocambo` (`#5`), o servidor WebDAV `/dav` (`dav-server`) e a autenticação LLDAP (`ldap3`) foram removidos do `gralha` para eliminar duplicação de drives e credenciais.

### 2.3. Ingestão Centralizada no Mocambo vs. Fallback Local
* **Fluxo principal:** O `mocambo` recebe o arquivo no drive WebDAV/Web UI, move para `Gralha/acervo/` e notifica `POST /api/internal/ingest` (`Authorization: Bearer`).
* **Fallback local (`#9`):** O watcher (`notify`) em `data/users/<username>/entrada/` permanece ativo apenas para uso local/CLI sem Mocambo, com reconciliação periódica de 5 s.
  * **Filtro estrito de eventos (`Create | Modify | Remove`):** O callback do watcher **deve** descartar `EventKind::Access` (como `IN_OPEN` / `IN_CLOSE_NOWRITE` emitidos pelo inotify no `read_dir` de `scan_entradas_into_queue`). Sem esse filtro, o próprio scan gera eventos de acesso que re-acordam o loop continuamente (bug `#9`, ~68k aberturas/s e >100% CPU).
  * **Alternativas descartadas:** (a) *Remover o watcher mantendo apenas polling* — descartada por degradar a latência do fallback local em CLI/testes; (b) *Apenas debounce/cooldown* — descartada por mascarar o sintoma sem impedir a tempestade de eventos `inotify` na thread `notify-rs`.

### 2.4. Deploy Docker GPU (`obizero`), Desligamento Gracioso (`#10`), Sem Reboot Remoto e Rótulo Personalizável
* **Deploy:** Container `USER 1000:1000` (`Dockerfile` + `compose.yaml`, com `init: true` como reaper de zumbis do healthcheck) com `healthcheck` em `/healthz` e reserva de GPU NVIDIA.
* **Desligamento gracioso (`#10`):** O subcomando `serve` registra handler explícito para `SIGTERM` e `SIGINT` acoplado a `axum::serve(...).with_graceful_shutdown(...)`, abortando as tasks de fundo (`watcher` e `worker`) e encerrando com código `0` sem aguardar o timeout de `SIGKILL` (10 s). Jobs interrompidos em execução continuam sendo recuperados no próximo boot por `recover_interrupted_jobs()`.
  * **Alternativas descartadas:** (a) *Confiar apenas em `init: true` (`tini`) sem handler no binário* — descartada porque `SIGKILL`/encerramento abrupto não faz drain das conexões HTTP nem checkpoint limpo do SQLite WAL; (b) *Aumentar `stop_grace_period`* — descartada por não resolver a ausência de tratamento de `SIGTERM` em PID 1.
* **Sem reboot remoto:** Removido qualquer endpoint de reinício remoto. A aba **Sistema** é restrita a administradoras (`Remote-Groups` ∩ `admin_groups`) e exibe apenas fila global, saúde dos serviços e logs recentes.
* **Rótulo de falante dominante personalizável:** O JSON em disco preserva IDs brutos (`SPEAKER_00`, `SPEAKER_01`); cada usuária personaliza seu rótulo (padrão `"Professora"`) via `PATCH /api/me/preferences` sem reprocessar o áudio.
* **Player fixo na barra inferior:** Um único `<audio>` global na SPA mantém a reprodução contínua ao trocar de aba.

### 2.5. Pureza DDD (`KOLLONTAI-003`) e Desacoplamento por Cargo Features
* `src/domain/` contém exclusivamente tipos puros, regras de chunking/diarização/fila e *traits* (`ports.rs`), **sem** `std::fs`, `std::net`, SQL ou HTTP.
* Motores pesados ficam atrás de features (`whisper-cpu`, `whisper-cuda`, `onnx`) para que testes unitários, de integração e mutação rodem em segundos no CI sem GPU.

### 2.6. Qualidade Whisper (`q8_0` + `BeamSearch` + Silero VAD + DTW), Diarização ONNX e Resumo (`qwen2.5:3b`)
* **Quantização e Beam Search (`q8_0`, `beam_size = 3` padrão):** O modelo padrão é `ggml-large-v3-turbo-q8_0.bin` (~1,6 GB de VRAM na GTX 1050, qualidade equivalente a `fp16`). O `whisper_beam_size` padrão é `3` por usarmos placa Pascal (`GTX 1050`, sem Tensor Cores); em GPUs com Tensor Cores (Turing/Ampere+, ex.: `RTX 3060 Ti`), recomenda-se `whisper_beam_size = 5` (`GRALHA_WHISPER_BEAM_SIZE=5`).
* **Anti-loop, Silero VAD e DTW palavra a palavra:** Ativados `no_context = true` (`condition_on_previous_text=False`), `suppress_blank = true`, `suppress_nst = true`, fallback de temperatura (`0.2`), Silero VAD nativo (`ggml-silero-v5.1.2.bin`, ~885 KB) e DTW (`DtwModelPreset::LargeV3Turbo`) com `token_timestamps = true` (populando `words` no JSON sem precisar do `wav2vec2` de 1,2 GB), além de deduplicação consecutiva e junção de micro-segmentos em `src/domain/transcript.rs`.
* **Diarização ONNX direta em `ort =2.0.0-rc.15` + `ndarray 0.17`:** Roda `segmentation-3.0.onnx` + `wespeaker.onnx` (fbank 80 + clustering cosseno). *Alternativa descartada:* crate `pyannote-rs` (fixa `ort 2.0.0-rc.10` e conflita com `fastembed 7.8`, que exige `ort =2.0.0-rc.15`).
* **Ollama `qwen2.5:3b` (`keep_alive: 0`):** Mantido como padrão por produzir resumos em português superior ao `llama3.2:3b`.

### 2.7. Contrato de Versão da Biblioteca e CLI (Lilya 2.3.0 §6.2)
* **`src/lib.rs`:** Exporta `pub const VERSION: &str = env!("CARGO_PKG_VERSION");` na raiz pública da crate.
* **Flags de CLI em `src/main.rs`:**
  * `gralha --version` (`-V`): Imprime `gralha <VERSION>` (string integral de `VERSION`, garantindo paridade com `LILYA-009`).
  * `gralha --version --all`: Lista a versão principal do binário, features habilitadas (`whisper-cpu`, `whisper-cuda`, `onnx`) e versões dos componentes principais embutidos.
  * `gralha --version --json`: Emite JSON estruturado legível pelo Kombinat contendo `name`, `version` (`VERSION`), `pkg_version` (`gralha::VERSION`), `features` e `components`.

### 2.8. Resiliência e Base do `Dockerfile` (`debian:trixie-slim` + CUDA 12.4)
* **Base `debian:trixie-slim` (`contrib non-free non-free-firmware`):** Adotada para builder e runtime porque traz GLIBC 2.41 + GCC 14 (`libstdc++6`) compatíveis com o binário pré-compilado do `ort-sys@2.0.0-rc.15` (`__isoc23_strtoll`, `_M_replace_cold`), mantendo simultaneamente CUDA 12.4.1 (`nvidia-cuda-toolkit`, `libcudart12`, `libcublas12`, `libcublaslt12`) suportado pelo driver NVIDIA `550.163.01` do `obizero`.
  * *Alternativas descartadas (para a Natasha):*
    1. `nvidia/cuda:12.4.1-devel-ubuntu22.04`: glibc 2.35 e libstdc++ 12 quebram a linkagem estática do `libort_sys.rlib`.
    2. `nvidia/cuda:12.6.3-devel-ubuntu24.04`: não há tag `12.4.*` em Ubuntu 24.04 e o driver `550.163.01` do host limita CUDA nativo a 12.4.
* **Precedência de erro:** `set -eu` e separação de comandos impedem que `|| true` oculte falhas de compilação do `cargo build --release`.
* **Arquiteturas CUDA configuráveis:** `ARG CMAKE_CUDA_ARCHITECTURES="61;75;86"` mantém portabilidade por padrão e permite `--build-arg CMAKE_CUDA_ARCHITECTURES=61` na Pascal GTX 1050 do `obizero`.
* **Cache BuildKit isolado:** `--mount=type=cache` para `/usr/local/cargo/registry`, `/usr/local/cargo/git`, `/root/.cache/ort.pyke.io` e `id=gralha-trixie-target` em `/app/target` (evitando contaminação por objetos GCC 11 antigos), copiando `/app/target/release/gralha` para `/tmp/gralha-bin` e eventuais `libonnxruntime*.so*` para `/tmp/ort-libs/` dentro do mesmo `RUN`.

### 2.9. Ingestão por Referência e Streaming via Mocambo (`#5`)
* **Endpoint interno (`POST /api/internal/ingest`):** Autenticado em tempo constante via `Authorization: Bearer <GRALHA_INTERNAL_API_TOKEN>` (fail-closed `401`). Recebe `{ user_id, sha256, filename, file_id? }`, valida `Username`, hash e extensão de áudio suportada (`400`), garante a usuária no SQLite, enfileira o job com `mocambo_sha256` e acorda o worker (`202 Accepted`).
* **Worker sem duplicação em disco:** Quando `jobs.mocambo_sha256` está preenchido, o worker baixa o áudio de `<GRALHA_MOCAMBO_URL>/api/internal/files/by-hash/{sha256}` (enviando `Authorization: Bearer` e `X-User`) para um `TempDir` isolado em `data/`, executa `ffmpeg` → Whisper → diarização → exportação de JSON/TXT/resumo sem copiar para `acervo_audios/`, grava `lessons.mocambo_sha256` e remove o temporário ao sair do escopo.
* **Proxy de áudio (`GET /api/audio/{filename}`):** Se `lessons.mocambo_sha256` existir, faz proxy em streaming repassando `Range` / `If-Range`, `X-User` e `X-Groups` (`Remote-Groups`) para o Mocambo (`200`/`206`/`416`); se o Mocambo responder `404`, devolve `404` explícito informando remoção na origem. Quando `mocambo_sha256` é `NULL`, mantém o fallback local em `acervo_audios/` (acervo v1 e testes herméticos), assim como o `watcher.rs` sobre `entrada/`.
* **Alternativas descartadas (Natasha):**
  * *Copiar áudio para `acervo_audios/`:* duplicaria centenas de MB por aula entre Mocambo e Gralha.
  * *Referenciar caminho físico do drive:* quebraria se a usuária movesse ou renomeasse arquivos no Mocambo.
  * *Compartilhar volume Docker de `acervo_audios/`:* acoplaria containers e dessincronizaria o índice do Mocambo.

---

## 3. Estrutura de Diretórios em Runtime

```text
data/
├── gralha.sqlite                  # Banco único: users, jobs, lessons, chunks
└── users/
    └── <username>/                # Provisionado automaticamente no 1º acesso
        ├── entrada/               # [WEBDAV + WATCHER] Áudios aguardando fila
        ├── entrada_erro/          # [QUARENTENA] Áudios após 3 falhas + .erro.txt
        ├── acervo_audios/         # Áudios originais arquivados
        ├── transcricoes_json/     # <stem>.json (contrato v1)
        ├── transcricoes_txt/      # <stem>.txt e <stem>_puro.txt
        └── resumos_md/            # <stem>.md (gerado pelo Ollama)
models/                            # Compartilhado entre todas as usuárias
├── whisper/
├── diarization/
└── embeddings/
logs/
```

---

## 4. Roadmap de Fases

- **Fase 0:** Adequação estrita GOST/Lilya `2.2.0` (`lunokhod` 27/27) e reorganização DDD.
- **Fase 1:** Domínio puro completo (`user`, `transcript`, `chunking`, `job`, `ports`).
- **Fase 2:** SQLite (`db.rs`), Auth Authelia/LLDAP (`auth.rs`), WebDAV (`/dav`) e Fila/Watcher.
- **Fase 3:** Áudio (`ffmpeg`), Transcrição (`whisper-rs`), Diarização ONNX e Exportação atômica.
- **Fase 4:** Embeddings (`fastembed`), Busca Semântica, Resumo Ollama (*map-reduce*) e CLI (`summarize`, `reindex`, `import-v1`).
- **Fase 5:** Interface Web Axum + SPA com player global fixo + OpenAPI 3.1.
- **Fase 6:** CI hermético, container GPU (`obizero`) + guia Caddy/Authelia e validação com áudio de referência (~107 min).
