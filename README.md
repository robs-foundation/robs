<p align="center">
  <img src="docs/robs-logo.svg" alt="ROBS Logo" width="148" />
</p>

<h1 align="center">ROBS - Rust OBS Studio</h1>

<p align="center">
  <img src="docs/gemini-logo.svg" alt="Gemini Logo" width="24" align="absmiddle" />
  &nbsp;<strong>Entirely made by Gemini 4 Neon.</strong>
</p>

A full, clean-room rewrite of OBS Studio in Rust, powered by **`wgpu`** for GPU compositing/filtering/transitions and **`egui`** (`eframe` + `egui_dock`) for the desktop Studio UI and native installer.

> **Clean-Room Notice:** ROBS does not link against or wrap `libobs`. Every subsystem - scene graph, 6-track audio DSP mixer, WGSL GPU compositor, platform capture, Hybrid MP4/FLV/RTMP media pipeline, OBS WebSocket v5 server, 1:1 legacy OBS Studio auto-migrator, desktop Studio frontend, and native setup wizard - is written from scratch in pure Rust.

## Screenshots

<p align="center">
  <img src="docs/screenshots/robs-studio.png" alt="ROBS Studio Main Window" width="100%" />
</p>

| Studio Mode (Preview / T-Bar / Program) | 9-Tab OBS 32 Settings Dialog |
| :---: | :---: |
| ![ROBS Studio Mode](docs/screenshots/robs-studio-mode.png) | ![ROBS Settings Dialog](docs/screenshots/robs-settings.png) |

## Highlights
- **1:1 OBS Studio Parity, Dramatically Faster:** Zero-copy `wgpu` (DX12/Vulkan/Metal) compositing shared straight into `egui`, generation-tracked dirty texture upload elision, lock-free multi-track audio DSP, sub-second cold startup, and built-in fixes for upstream OBS issues (Studio Mode state desync #14217, recording timer drift #14268, start/stop leaks #13446/#13803).
- **Automatic Legacy OBS Migration (`robs-migrate` + `robs-setup`):** Automatically detects `%APPDATA%/obs-studio` (`~/.config/obs-studio` / macOS App Support) and imports `global.ini`, `user.ini`, profiles (`basic.ini`, `service.json`, encoders, hotkeys), and v1/v2 scene collections (`basic/scenes/*.json`) non-destructively in 1 click.
- **Native Installer (`robs-setup`):** 5-step Yami-themed `egui` wizard (plus `--silent` / `--dry-run` / `--uninstall` CLI flags) with Windows Start Menu/Desktop shortcuts, Add/Remove Programs registration, hardware Auto-Configuration, and 1-click OBS migration.
- **OBS WebSocket v5 + Native MCP Server Built In:** Full OBS WebSocket v5 (OpCodes 0-9, SHA-256 auth, 54 requests) plus an embedded Model Context Protocol (MCP) JSON-RPC 2.0 server (`http://127.0.0.1:4456/mcp` and `robs --mcp` stdio bridge) with 26 tools and 4 resources so AI assistants can inspect, edit scenes/sources/audio/hotkeys/settings, and control recording live.
- **Zero-Stutter Windows Graphics Capture & Hardware MP4 Recording:** Native D3D11 Windows Graphics Capture (`WGC`) eliminates OpenGL/Vulkan game capture stalls, paired with hardware-accelerated Windows Media Foundation H.264 + AAC MP4 recording (VLC-ready) and high-resolution timer frame pacing up to 240 FPS.

## AI / MCP Integration

ROBS starts a local Streamable HTTP MCP server on `http://127.0.0.1:4456/mcp` automatically (toggleable from **Tools -> Stop/Start MCP Server**), and also ships a stdio bridge via `robs --mcp` (which forwards to a running ROBS instance or edits your config offline):

```json
{
  "mcpServers": {
    "robs": {
      "command": "C:\\Program Files\\ROBS\\robs.exe",
      "args": ["--mcp"]
    }
  }
}
```

## Workspace Crate Map

```
crates/
├── robs-core       # Scene graph, transforms/bounds/crop/snap, properties, events, hotkeys, undo/redo, persistence
├── robs-audio      # 6-track planar f32 mixer, Catmull-Rom resampler, Cubic/IEC/Log faders, 5x true-peak meter, 9 DSP filters
├── robs-gpu        # wgpu 30 + WGSL compositor, 7 blend modes, 5 scalers, 10 video filters + 3D LUTs, 7 transitions
├── robs-sources    # Built-in sources: Color, Image (w/ animated GIF & hot-reload), Slideshow, Text, Test Pattern, Media
├── robs-capture    # Cross-platform capture traits, OBS window matching, Windows (WGC/GDI/WASAPI), Linux (X11/Wayland Portal/V4L2/PipeWire/Pulse), macOS (ScreenCaptureKit/AVFoundation/CoreAudio), & Synthetic
├── robs-media      # PacketInterleaver, Hybrid MP4/MOV & FLV muxers, pure-Rust RTMP (drop/DBR/reconnect), Replay Buffer, Services
├── robs-websocket  # Full OBS WebSocket v5 server (SHA-256 auth, 54 requests, batches, live events)
├── robs-migrate    # Non-destructive 1:1 legacy OBS Studio auto-detector & config/profile/scene-collection migrator
├── robs-app        # Desktop Studio UI (`robs` binary) - eframe/wgpu + egui + egui_dock, Yami dark theme
└── robs-setup      # Native Setup & OBS Migration Wizard (`robs-setup` binary)
```

## Documentation
- [`PLAN.md`](PLAN.md) - Architecture roadmap & milestone log
- [`docs/architecture.md`](docs/architecture.md) - High-level dataflow & subsystem design
- [`docs/crate-boundaries.md`](docs/crate-boundaries.md) - Strict workspace DAG & invariants
- [`docs/audio-dsp.md`](docs/audio-dsp.md) - Multi-track mixer, metering & 9 DSP filters
- [`docs/gpu-compositor.md`](docs/gpu-compositor.md) - `wgpu` + WGSL compositor, scalers, filters & transitions
- [`docs/media-and-migration.md`](docs/media-and-migration.md) - Capture, Hybrid MP4, RTMP, WebSocket v5 & OBS migration
- [`docs/obs-parity-and-fixes.md`](docs/obs-parity-and-fixes.md) - OBS 31/32 parity, upstream bug fixes & speedups
- [`docs/studio-ui-and-setup.md`](docs/studio-ui-and-setup.md) - Desktop Studio UI & `robs-setup` installer guide

## Building, Testing & Running

```bash
# Verify entire workspace (438 unit + headless GPU + E2E tests)
cargo check --workspace --all-targets
cargo test --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps

# Run ROBS Studio
cargo run --release --bin robs

# Run ROBS Setup & OBS Migration Wizard (GUI or headless CLI)
cargo run --release --bin robs-setup
cargo run --release --bin robs-setup -- --dry-run
```
