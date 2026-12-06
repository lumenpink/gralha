# gralha

Estação multiusuária local em Rust para ingestão integrada ao Mocambo, transcrição em GPU (`whisper.cpp`), diarização ONNX, busca semântica em SQLite e resumo pedagógico via Ollama (`qwen2.5:3b`).

## Documentação

- [Guia de Uso (Usuárias)](docs/user/guia-uso.md)
- [Especificação Arquitetural (SPEC.md)](SPEC.md)
- [Contrato OpenAPI 3.1 (docs/openapi.yaml)](docs/openapi.yaml)
- [Guia de Deploy (obizero / Docker + Authelia)](docs/dev/deploy-obizero.md)

## Nota de Tuning GPU (`beam_size`)

O padrão `whisper_beam_size = 3` (`GRALHA_WHISPER_BEAM_SIZE`) equilibra velocidade e precisão em placas **Pascal** sem Tensor Cores (como a GTX 1050 do `obizero`). Em placas com **Tensor Cores** (Turing/Ampere+, ex.: RTX 3060 Ti), recomenda-se usar `whisper_beam_size = 5`.

## Comandos Principais

```bash
cargo run --features whisper-cuda,onnx -- download-models
cargo run --features whisper-cuda,onnx -- serve
gralha --version --json
```

---

Orgulhosamente produzido por uma [travesti latina](https://travesti.2lp.in/pt/) 🏳️‍⚧️ :)  
gralha v0.1.0-dev.28+20261206.6dd1ba5 • por [Lumen Pink](https://lumen.pink) • Brasil 🇧🇷 • [GPL-3.0](LICENSE)
