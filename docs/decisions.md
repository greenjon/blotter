# Blotter: technical decisions

Blotter is a projection-mapping application. This file records the decisions
that shape the codebase and the reasons behind them. When a decision changes,
edit its entry and say why.

## Scope

- **Mapping only.** Surfaces, warps, masks, edge blending, input routing and
  multi-projector output. No generative content, effects or shader graphs.
  Content comes from other applications or from video files.
- **Inputs:** Spout (Windows), Syphon (macOS), PipeWire (Linux), NDI (all
  platforms, including Android), video files.

## Platforms

| Platform | Status | Notes |
|---|---|---|
| Linux x86_64 | Required | Primary development platform |
| Linux arm64 | Required | Including Raspberry Pi 4/5-class GPUs |
| macOS arm64 | Wanted | |
| Windows x86_64 | Wanted | |
| Android | Nice to have | Same binary as desktop, as renderer and/or remote controller |

CI builds and smoke-tests every platform except Android on each push.

## Language: Rust

The code is written almost entirely by an AI agent. Rust's type system and
borrow checker catch at compile time many mistakes that C++ would only show at
run time, often mid-show. Cargo builds the same way on every target, while
cross-platform CMake with native dependencies is a large source of friction.
Rust targets for arm64 Linux and arm64 macOS are Tier 1, and pure-Rust
dependencies compile from source, so there are no missing prebuilt binaries
for arm64.

C++ with Dear ImGui was the main alternative. It would make the native
texture-sharing SDKs easier to use, but that benefit is limited to a few small
FFI modules.

## Graphics: OpenGL 3.3 core / OpenGL ES 3.0 via `glow`

All three texture-sharing systems support OpenGL directly:

- **Spout:** D3D11 shared texture → `WGL_NV_DX_interop2`
- **Syphon:** IOSurface → `CGLTexImageIOSurface2D` (Syphon's GL server/client)
- **PipeWire:** DMA-BUF → `EGL_EXT_image_dma_buf_import`

GLES 3.0 also covers Android and Raspberry Pi. The Pi 5 driver only offers
desktop GL 3.1 but full GLES 3.1.

**Shader rule:** every shader is written in the GLSL ES 3.00 subset. Shader
sources have no `#version` line; the renderer prepends `#version 330 core`
or `#version 300 es` at run time, depending on the context.

**Rejected:** `wgpu`, because importing external textures means unsafe,
backend-specific code, which defeats the point of using it. Vulkan, because
it is far more code for no user-visible benefit at this scale.

**Known risk:** Apple has deprecated OpenGL on macOS. It still works,
Syphon-GL still works, and the renderer sits behind a small interface so a
Metal backend can be added later.

## Windowing and UI

- `winit` + `glutin` handle windows and GL contexts. We own the event loop so
  we can put fullscreen output windows on specific monitors and respond to
  display hot-plug. Frameworks like eframe hide that control.
- `egui` (through `egui-winit` + `egui_glow`) draws the editor UI. It is
  immediate-mode and works like Dear ImGui. It also runs on Android.

## Architecture

```
blotter-core    project model + serializable Commands (single source of truth)
blotter-render  GL renderer: reads the model, draws warped surfaces
blotter-ui      egui editor: reads the model, emits Commands, never touches GL state
blotter         the binary: windows, event loop, mode selection
```

- **The UI never mutates the model directly.** It produces `Command`s, and the
  core applies them. That gives undo/redo for free. It also means a remote
  editor can send the same commands over a network.
- **One binary, three modes** (planned):
  - `blotter`: editor + renderer on one machine
  - `blotter --headless`: render node, one per projector machine
  - `blotter --remote <host>`: editor controlling a remote render node
- **Network control** (planned): commands and state sync over WebSocket, plus
  OSC input for show control.
- The Android build is the same binary, which gives both Android roles without
  a second codebase.

## Other dependencies (planned)

| Need | Choice |
|---|---|
| PipeWire | `pipewire` crate (official freedesktop bindings) |
| Syphon | Syphon framework built from source, called via `objc2` |
| Spout | Small C shim over SpoutLibrary, called via FFI |
| NDI | NDI SDK (C), via FFI. The SDK ships x86_64, aarch64 and universal macOS binaries |
| Video files | FFmpeg (`ffmpeg-next`) with hardware decode |
