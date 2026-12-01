# pixelvoice-linux

Standalone **Ubuntu / Linux** voice dictation overlay written in **Rust** using [`pixelvoice-core`](https://github.com/one-mb-rai/pixelvoice-core).

## Features
- **Automatic Input-Focus Detection (AT-SPI2)**: Listens to AT-SPI2 focus events over D-Bus (`atspi` + `zbus`) to detect editable fields (`Entry`, `Text`, `DocumentText`, `Paragraph`, `ComboBox`, etc.) while hiding on password fields.
- **Non-Focus-Stealing Floating Mic**: Circular X11/XWayland utility window (`x11rb` + `SHAPE` + `WM_HINTS.input=false` + `_NET_WM_STATE_ABOVE`) that floats above active windows without stealing keyboard focus.
- **Gemini + Offline `whisper.cpp` + Hybrid Modes**:
  - `gemini`: Google Gemini multimodal audio + Rambler cleanup.
  - `local_whisper`: Offline `whisper.cpp` via `whisper-rs` (`--features local-whisper`) or `whisper-cli` executable + offline Rust Rambler cleanup.
  - `hybrid_whisper_gemini`: Offline `whisper.cpp` transcription + Gemini Rambler cleanup.
  - `mock`: Offline test mode.
- **Text Injection**: Uses AT-SPI2 `EditableText::insert_text` first, then the XDG Desktop `RemoteDesktop` portal (`ashpd` keyboard keysyms—works across native Wayland apps like GNOME Terminal, Firefox, Chrome, and editors after a 1-time system prompt), then `wtype`, then clipboard + X11 `XTest` fallback.

## Build & Run on Ubuntu
```bash
cargo build --release
./target/release/pixelvoice-linux
```
To keep the floating mic permanently visible for testing across all windows/terminals:
```bash
./target/release/pixelvoice-linux --always-show
```
To override the backend on startup (`gemini`, `whisper`, `hybrid`, `mock`):
```bash
./target/release/pixelvoice-linux --always-show --backend whisper
```
To download the offline `ggml-base.en.bin` (~142 MB) Whisper model into `~/.config/pixelvoice/models/` (auto-selected when no API key is set):
```bash
./target/release/pixelvoice-linux --download-whisper
```
To embed `whisper.cpp` directly into the binary (requires `cmake`, `g++`, `libclang-dev`):
```bash
cargo build --release --features local-whisper
```

## Controls
- **Left-click mic**: Start / stop voice dictation
- **Drag mic**: Reposition floating button
- **Right-click mic**: Cycle backend (`Gemini` -> `LocalWhisper` -> `HybridWhisperGemini` -> `Mock`)
- **Middle-click mic**: Toggle `Rambler` / `Verbatim`

## Configuration
Stored at `~/.config/pixelvoice/config.json` (or `GEMINI_API_KEY` / `OPENAI_API_KEY` environment variables).

## Related Repositories
- **Core**: [`one-mb-rai/pixelvoice-core`](https://github.com/one-mb-rai/pixelvoice-core)
- **Windows**: [`one-mb-rai/pixelvoice-windows`](https://github.com/one-mb-rai/pixelvoice-windows)
- **Android**: [`one-mb-rai/pixelvoice-android`](https://github.com/one-mb-rai/pixelvoice-android)
