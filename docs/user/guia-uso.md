# Guia de Uso — Gralha

Bem-vinda ao **Gralha**, sua estação pessoal para enviar gravações de aula, gerar transcrições com separação de falantes, resumos de estudo e pesquisar trechos por significado.

## 1. Como Enviar Aulas pela Rede (WebDAV)

Cada usuária enxerga exclusivamente a sua própria pasta de envio (`entrada/`). Basta arrastar os arquivos de áudio (`.mp3`, `.m4a`, `.wav`, `.ogg`, `.flac`, `.webm`) ou vídeos (`.mp4`, `.mkv`) para lá:

- **Windows:** Abra o *Explorador de Arquivos* → *Este Computador* → *Mapear unidade de rede* → informe `https://gralha.lohn.in/dav/` e entre com seu usuário e senha do portal.
- **Linux (Nautilus / Dolphin):** Conecte-se ao servidor usando `davs://gralha.lohn.in/dav/`.
- **macOS (Finder):** Pressione `Cmd + K` e conecte em `https://gralha.lohn.in/dav/`.

Assim que o envio terminar, o arquivo entra automaticamente na fila de processamento e some da pasta `entrada/` após ser arquivado com segurança no seu acervo.

## 2. Navegação e Player Contínuo

- O player de áudio fica **fixo na barra inferior** da tela.
- Você pode trocar de aba (explorar o **Acervo**, pesquisar na **Busca Semântica** ou ajustar **Preferências**) sem interromper a aula que está ouvindo.
- Ao clicar em qualquer trecho com timestamp na transcrição, o áudio salta direto para aquele segundo.

## 3. Rótulo da Falante Dominante

Na aba **Preferências**, você pode escolher como a falante principal será exibida nos textos e resumos (o padrão é `Professora`). A mudança vale imediatamente sem precisar reprocessar áudios antigos.
