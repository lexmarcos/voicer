# Voicer

**English** · [Português](README.pt-BR.md)

A simple, good-looking voice recorder for Linux that uses AI to clean the background noise out of your recordings.

![Voicer](docs/screenshot.png)

## What it does

- **Record** with one click (or the `R` key). If your computer crashes, the recording is not lost.
- **Edit** the simple way: select a part with the mouse and cut, copy, paste or delete it. You can also raise the volume, fade the start and end, and undo anything.
- **Isolate the voice:** removes noise, music and background sounds, leaving only the speech. You hear the before and after, then decide whether to apply it.
- **Tidy up a narration** with four voice tools. Each one shows what it will change and lets you compare before and after before you apply it:
  - **Silences:** shortens long pauses without cutting into words. Good for YouTube and Instagram videos.
  - **Mouth clicks:** removes the small clicks of a dry mouth and softens lip smacks in the pauses.
  - **Pitch:** makes the voice deeper or higher, optionally keeping its natural timbre.
  - **Speed:** speeds speech up or slows it down without changing the voice's pitch.
- **Open and save** common audio files (MP3, WAV, FLAC, OGG, M4A). You can also drag a file into the window.

Everything runs on your computer. No audio is ever sent to the internet.

The app's interface is in Brazilian Portuguese.

## How to install

You need [Rust](https://rustup.rs) installed. On Ubuntu, open a terminal in the project folder and run:

```sh
sudo apt install libasound2-dev libxkbcommon-x11-dev pkg-config
packaging/install.sh
```

Then look for **Voicer** in your applications menu.

The first time you use "Isolar voz" (isolate voice), the app downloads the AI (about 300 MB). This only happens once.

To uninstall, run `packaging/install.sh --uninstall`. Your recordings are kept.

## Handy shortcuts

| Key | Action |
|---|---|
| `R` | Record / stop |
| `Space` | Play / pause |
| `Ctrl` + `Z` | Undo |
| `Delete` | Delete the selection |
| `Ctrl` + `I` | Isolate the voice |
| `Ctrl` + `E` | Export |

## Credits

Built with [GPUI](https://gpui.rs). Voice isolation uses the [Inworld Voice Isolator](https://huggingface.co/inworld/voice-isolator), run through [audio.cpp](https://github.com/0xShug0/audio.cpp).
