# Voicer

[English](README.md) · **Português**

Um gravador de voz simples e bonito para Linux, que limpa o barulho de fundo das suas gravações com inteligência artificial.

![Voicer](docs/screenshot.png)

## O que dá para fazer

- **Gravar** com um clique (ou a tecla `R`). Se o computador travar, a gravação não se perde.
- **Editar** do jeito mais simples: selecione um trecho com o mouse e corte, copie, cole ou apague. Também dá para aumentar o volume, suavizar o começo e o fim e desfazer qualquer coisa.
- **Isolar a voz:** remove ruído, música e barulho de fundo, deixando só a fala. Você ouve o antes e o depois e decide se aplica.
- **Deixar uma narração redonda** com quatro ferramentas de voz. Cada uma mostra o que vai mudar e deixa você comparar o antes e o depois antes de aplicar:
  - **Silêncios:** encurta as pausas longas sem cortar palavras. Ótimo para vídeos de YouTube e Instagram.
  - **Estalos:** remove os estalinhos de boca seca e suaviza os ruídos de lábio nas pausas.
  - **Tom:** deixa a voz mais grossa ou mais fina, mantendo o timbre natural se você quiser.
  - **Velocidade:** acelera ou desacelera a fala sem mudar o tom da voz.
- **Abrir e salvar** arquivos de áudio comuns (MP3, WAV, FLAC, OGG, M4A). Também dá para arrastar um arquivo para a janela.

Tudo roda no seu computador. Nenhum áudio é enviado para a internet.

A interface do app é em português.

## Como instalar

Você precisa do [Rust](https://rustup.rs) instalado. No Ubuntu, abra o terminal na pasta do projeto e rode:

```sh
sudo apt install libasound2-dev libxkbcommon-x11-dev pkg-config
packaging/install.sh
```

Depois é só procurar **Voicer** no menu de aplicativos.

Na primeira vez que você usar "Isolar voz", o app baixa a inteligência artificial (cerca de 300 MB). Isso acontece uma única vez.

Para desinstalar, rode `packaging/install.sh --uninstall`. Suas gravações continuam guardadas.

## Atalhos úteis

| Tecla | Ação |
|---|---|
| `R` | Gravar / parar |
| `Espaço` | Tocar / pausar |
| `Ctrl` + `Z` | Desfazer |
| `Delete` | Apagar o trecho selecionado |
| `Ctrl` + `I` | Isolar a voz |
| `Ctrl` + `E` | Exportar |

## Créditos

Feito com [GPUI](https://gpui.rs). A isolação de voz usa o [Inworld Voice Isolator](https://huggingface.co/inworld/voice-isolator), que roda pelo [audio.cpp](https://github.com/0xShug0/audio.cpp).
