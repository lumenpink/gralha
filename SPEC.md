# SPEC.md — Especificação Arquitetural do `gralha`

> Documento de especificação técnica do projeto **gralha**, sucessor em Rust da **Estação de Aulas** (`estacao_aulas/ROADMAP_RS.md`), ampliado com **isolamento multiusuário**, **autenticação integrada ao Authelia/LDAP** e **ingestão via WebDAV**.

---

## 1. Visão Geral

O `gralha` é um binário único em Rust (`gralha`) que unifica:
1. **Servidor Web (`axum`):** Interface SPA embutida (5 abas + barra de progresso SSE), API REST e streaming de áudio `HTTP 206 Partial Content`.
2. **Servidor WebDAV embutido (`dav-server`):** Montagem da pasta de ingestão `entrada/` como unidade de rede (Windows/Linux/macOS) por usuária autenticada.
3. **Worker de Processamento Sequencial:** Fila única global para GPU (garantindo uso seguro dentro de 4–8 GB de VRAM), decodificação `ffmpeg`, transcrição (`whisper-rs` CUDA/CPU), diarização (`pyannote-rs` / `sherpa-rs` ONNX), indexação semântica (`fastembed` + SQLite) e resumo pedagógico (Ollama `qwen2.5:3b` com `keep_alive: 0`).
4. **Baixador Resiliente (`reqwest` + `Range` + `sha2`):** Download retomável com detecção de travamento (*stall timeout* 30s / `< 10 KB/s`) e verificação `.verified.json`.

---

## 2. Árvore de Decisões Arquiteturais (e Alternativas Descartadas)

### 2.1. Banco Vetorial e Metadados: SQLite Único com `user_id`
* **Decisão Adotada:** Um único banco `data/gralha.sqlite` contendo a tabela `users`, `lessons` e `chunks` (com coluna indexada `user_id` e vetor `f32[384]`).
* **Alternativas Descartadas:**
  * *Um arquivo `.sqlite` por usuária:* Descartada por multiplicar handles de conexão em memória, dificultar migrações de schema e complicar backups atômicos. O isolamento lógico por `WHERE user_id = ?` em todas as queries garante separação estrita sem fragmentar o banco.

### 2.2. Autenticação: Authelia (`Remote-User`) na Web UI + Basic Auth via LDAP no WebDAV
* **Decisão Adotada:**
  * **Web UI / API REST:** Quando atrás do proxy reverso com Authelia, confia no cabeçalho `Remote-User` (habilitado via `trusted_proxy_headers = true` e lista de IPs confiáveis). Em desenvolvimento local sem proxy, permite usuário padrão configurável ou login local opcional.
  * **WebDAV (`/dav`):** Clientes nativos de sistema operacional (Windows Explorer, `davfs2`, Finder) não seguem redirecionamentos HTML do Authelia. O endpoint `/dav` aceita **HTTP Basic Auth** e valida usuário/senha diretamente por **bind LDAP** (`ldap3` crate) contra o mesmo diretório LDAP usado pelo Authelia.
  * **Auto-provisionamento:** No primeiro acesso válido (via `Remote-User` ou WebDAV LDAP), o `gralha` cria o registro na tabela `users` e inicializa a árvore `data/users/<username>/`.
* **Alternativas Descartadas:**
  * *Gerenciar senhas locais separadas no SQLite:* Descartada porque duplicaria credenciais já existentes no LDAP do Authelia e aumentaria atrito operacional para as usuárias.
  * *Cookies de sessão no WebDAV:* Descartada porque o montador de drive do Windows não compartilha sessão de navegador.

### 2.3. Escopo da Montagem WebDAV: Apenas `entrada/` (Leitura/Escrita)
* **Decisão Adotada:** O ponto de montagem WebDAV expõe exclusivamente `data/users/<username>/entrada/` (permitindo `PUT`, `GET`, `DELETE`, `PROPFIND`, `MKCOL`). Assim que o arquivo é enviado por `PUT` e o stream fecha com sucesso, o próprio handler WebDAV pode sinalizar a fila de ingestão (além do *watcher* `notify` com verificação de estabilidade de 2s para cópias locais).
* **Alternativas Descartadas:**
  * *Expor também `acervo_audios/`, `transcricoes_txt/` e `resumos_md/` via WebDAV:* Descartada para manter o fluxo *"jogar na pasta e esquecer"*, evitando exclusão acidental do acervo processado pelo explorador de arquivos e reduzindo superfície de permissões mistas (RW/RO).

### 2.4. Fila Única Global de GPU para Múltiplas Usuárias
* **Decisão Adotada:** Embora cada usuária tenha sua própria pasta `entrada/` e seus próprios resultados isolados, existe **uma única fila FIFO global** `(user_id, path)` consumida por um único worker sequencial. A telemetria SSE (`/api/status/stream`) filtra os eventos para exibir o progresso real apenas à usuária dona do job ativo (e fila pendente para as demais).
* **Alternativas Descartadas:**
  * *Um worker por usuária:* Descartada porque execuções simultâneas de `whisper-rs` + ONNX estourariam os 4 GB VRAM da GTX 1050 (e os 8 GB da RTX 3060 Ti).

---

## 3. Estrutura de Diretórios em Runtime

```text
data/
├── gralha.sqlite                  # Banco único: users, lessons, chunks (embeddings 384d)
└── users/
    └── <username>/                # Provisionado automaticamente no 1º acesso
        ├── entrada/               # [WEBDAV + WATCHER] Áudios aguardando fila
        ├── entrada_erro/          # [QUARENTENA] Áudios com 3 falhas + <arquivo>.erro.txt
        ├── acervo_audios/         # Áudios processados e arquivados
        ├── transcricoes_json/     # <stem>.json (contrato compatível com estacao_aulas v1)
        ├── transcricoes_txt/      # <stem>.txt e <stem>_puro.txt
        └── resumos_md/            # <stem>.md (gerado pelo Ollama)
models/                            # Compartilhado entre todas as usuárias
├── whisper/
├── diarization/
└── embeddings/
logs/                              # Logs rotacionados
```

---

## 4. Contratos Preservados de `estacao_aulas`

Os formatos de saída em `transcricoes_json/<stem>.json`, `transcricoes_txt/<stem>.txt`, `transcricoes_txt/<stem>_puro.txt` e `resumos_md/<stem>.md` seguem integralmente os schemas definidos na seção 3 de `estacao_aulas/ROADMAP_RS.md`.

---

## 5. Roadmap de Implementação

1. **Fase 1 — Fundação, Config, CLI e Baixador Resiliente:** `config.rs`, `telemetry.rs`, `downloader.rs` (`Range`, stall timeout, SHA256), CLI `clap` (`serve`, `download-models`, `summarize`, `reindex`).
2. **Fase 2 — Auth (Authelia + LDAP) e WebDAV (`dav-server`):** Middleware `Remote-User`, cliente `ldap3` para Basic Auth no `/dav`, auto-provisionamento de pastas por usuária e fila global de ingestão.
3. **Fase 3 — Core de Áudio, Transcrição e Diarização:** `ffmpeg` → PCM 16 kHz mono, `whisper-rs` (CUDA/CPU) com drop explícito de VRAM, diarização ONNX (`"Professora"` dominante), exportação JSON/TXT.
4. **Fase 4 — Banco Vetorial SQLite, Busca Semântica e Ollama:** `db.rs` (`user_id` isolado), `fastembed`, `summarize.rs` (`qwen2.5:3b`, `keep_alive: 0`, map-reduce).
5. **Fase 5 — Interface Web Embutida (`axum`):** 5 abas + Leitor Sincronizado bidirecional + SSE filtrado por usuária + streaming `HTTP 206`.
