# Blotter

Projection mapping for Linux, macOS and Windows (Android planned).

Blotter maps video from other applications onto physical surfaces. It takes
input from Spout, Syphon, PipeWire, NDI and video files (planned), and you warp
each surface to fit. It does mapping only, with no effects or generative content.

**Status:** early scaffold. One editor window with draggable corner-pin
surfaces showing a test pattern.

## Build and run

Install Rust with [rustup](https://rustup.rs), then:

```sh
cargo run -p blotter
```

On Linux you need the usual X11/Wayland and Mesa (or vendor) GL libraries,
which desktop distributions already include.

Options: `--gles` forces OpenGL ES 3.0. `--smoke-frames N` draws N frames,
checks the output and exits (used by CI). `--help` lists them.

## Layout

| Crate | Role |
|---|---|
| `blotter-core` | Project model and commands (undo/redo, serializable) |
| `blotter-render` | OpenGL 3.3 / GLES 3.0 renderer |
| `blotter-ui` | egui editor; emits commands, never touches GL |
| `blotter` | The executable: windows, GL context, event loop |

Design decisions and their reasons are in [docs/decisions.md](docs/decisions.md).

## License

Blotter is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [LICENSE](LICENSE).
