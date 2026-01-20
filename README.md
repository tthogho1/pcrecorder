# rustpj — Screen recording prototype

This workspace contains a minimal Rust + egui prototype for a screen recording app. It provides an egui settings UI and a mock recording backend that generates test frames and saves PNGs to the output path. The project is structured so you can later plug in real capture (DXGI/PipeWire/X11) and replace the mock encoder with `rav1e` + MP4 muxing.

Quick commands

Build locally (Linux):

```bash
cargo build
```

Cross-compile for Windows (example):

```bash
rustup target add x86_64-pc-windows-gnu
sudo apt install mingw-w64
cargo build --target x86_64-pc-windows-gnu --release
```

Notes
- Current implementation writes PNG frames as a placeholder for the recording pipeline.
- The code includes clear integration points for `rav1e` encoding and MP4 muxing.
