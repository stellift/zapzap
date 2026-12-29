# zapzap

Um cliente alternativo ao WhatsApp Desktop feito com o objetivo de ser um experimento *usável* tentando alcançar a velocidade máxima e o menor consumo de RAM possível.

Tentamos essa otimização *especializando* o software:

- Existir apenas para o Brasil
- Existir apenas para o cliente

## Como compilar

O motor usa uma cópia enxuta do [whatsapp-rust](https://github.com/jlucaso1/whatsapp-rust) 0.7.0 ao lado deste repositório. `scripts/fetch-fork.sh` baixa o original e aplica `patches/whatsapp-rust-0.7.0.patch`.

- Linux (interface + motor + demo): instale o `cmake` (para a libopus das ligações) e rode `scripts/fetch-fork.sh && scripts/build-linux.sh && scripts/build-engine.sh` (Rust nightly com `rust-src`; com `musl-gcc` instalado e o alvo `x86_64-unknown-linux-musl`, o motor sai estático e usa menos memória); abra com `scripts/run-linux.sh` (ou `--demo`). O tema é claro; para o escuro, defina `ZAPZAP_THEME=dark`. Para um pico de memória menor ao abrir, rode `scripts/order-engine.sh` (precisa de `gdb`, `musl-gcc` e rede): ele registra as funções usadas e religa o motor com elas juntas.
- Windows (experimental, o motor padrão nunca foi usado com uma conta nesse sistema): `cargo build --release -p zapzap-lite -p zapzap-call` e `scripts/build-windows.sh` (nightly com `rust-src`). Deixe `zapzap-ui.exe`, `zapzap-lite.exe` e `zapzap-call.exe` na mesma pasta e abra o `zapzap-ui.exe` (na release ele se chama `zapzap.exe`).
- Motor antigo (usa bem mais memória): compile com `ZAPZAP_PACKAGE=zapzap-engine scripts/build-engine.sh` no Linux ou `cargo build --release -p zapzap-engine` no Windows, e abra com `--full`. Ele guarda os dados em outra pasta, então é preciso vincular o aparelho de novo. No Windows, os erros dele ficam em `%LOCALAPPDATA%\zapzap\zapzap.log`.
- macOS e FreeBSD: só o motor e o núcleo de demonstração (`cargo build --release -p zapzap-engine -p zapzap-core --bins`). A interface ainda não existe para esses sistemas.

## Instalar (Linux)

`scripts/install-linux.sh` (depois de compilar, ou de dentro da release descompactada) instala em `~/.local` e cria a entrada no menu. Os dados ficam em `~/.local/share/zapzap-lite`; os erros do motor, em `~/.local/state/zapzap.log`.

## Limitações

- Cliente não oficial: o WhatsApp pode suspender contas que o usam.
- Clique numa foto, áudio, vídeo ou documento para abri-lo no programa padrão do sistema; o `+` envia arquivos de até 64 MB (no Linux precisa do `zenity` ou do `kdialog`). No motor padrão o botão do microfone grava uma mensagem de voz (clique de novo para enviar, `Esc` cancela) e há um pedido de cancelamento de eco nas ligações, atendido só se o servidor de som tiver o módulo.
- Ligações de voz individuais são experimentais, só no Linux (o motor padrão fala direto com o PulseAudio ou PipeWire; o antigo usa `parec`/`pacat`) e o cancelamento de eco depende do servidor de som: use fones. Não há ligação em grupo nem de vídeo.
- Textos acima de 2 KiB são cortados. `Shift+Enter` quebra a linha na mensagem; a caixa de digitação a mostra como espaço.
- No motor padrão, a aba Status lista quem publicou nas últimas 24 h (clique para abrir; não é possível publicar) e as ligações recentes ficam guardadas. Canais ainda não aparecem.
- A lista guarda as 48 conversas com atividade mais recente.

Os workflows em `.github/workflows` fazem essas compilações a cada push e publicam os binários numa release quando se cria uma tag `v*`.
