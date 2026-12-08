# Blotter

Projection mapping for Linux, macOS and Windows, with an early Android build.

Blotter maps video onto physical surfaces. Each surface shows an image, a
video file, a camera or capture card (PipeWire on Linux), or a built-in
pattern, and you
warp it to fit with corners, a mesh and masks. Scenes, MIDI and OSC control
make it playable live; autosave, crash restart and source fallbacks make it
run unattended. It does mapping only, with no effects or generative
content. Spout, Syphon and NDI input are planned.

**Status:** early, in testing. See [docs/features.md](docs/features.md).

## Install

Test builds are attached to the
[releases](https://github.com/greenjon/blotter/releases):

- **Debian, Ubuntu, Raspberry Pi OS (64-bit)**: `blotter_*_amd64.deb` or
  `blotter_*_arm64.deb`. Install with `sudo apt install ./blotter_*.deb`,
  which pulls in GStreamer and the other libraries it needs.
- **Windows**: the zip. Unpack it anywhere and run `blotter.exe`;
  GStreamer is included.
- **macOS** (Apple Silicon and Intel, macOS 11 or later): the `.dmg`.
  Drag Blotter to Applications; GStreamer is included. The app isn't
  signed by Apple yet, so the first time, macOS refuses to open it: go to
  System Settings → Privacy & Security, and choose "Open Anyway" next to
  the message about Blotter. (Or run
  `xattr -dr com.apple.quarantine /Applications/Blotter.app` once.)
- **Android** (experimental): the `.apk`. See "Android" below for what
  works so far.
- Anything else: build it from source, below.

## Build and run

Install Rust with [rustup](https://rustup.rs), then:

```sh
cargo run -p blotter
```

On Linux you also need the PipeWire and GStreamer development headers and
libclang:

- Fedora: `sudo dnf install pipewire-devel gstreamer1-devel gstreamer1-plugins-base-devel alsa-lib-devel clang-devel`
- Debian/Ubuntu: `sudo apt install libpipewire-0.3-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libasound2-dev libclang-dev`

(ALSA is for MIDI controllers; `--no-default-features --features video`
builds without it.)

On macOS, `brew install gstreamer pkgconf`. GStreamer plays video files;
which formats work depends on its installed plugins (for H.264 and HEVC,
`gstreamer1-plugin-libav` on Fedora or `gstreamer1.0-libav` on
Debian/Ubuntu). To build without video files, and without GStreamer, use
`cargo run -p blotter --no-default-features`. Windows builds need the
MSVC GStreamer installer (choose the development install) and
`pkg-config`; see the `windows` job in `.github/workflows/ci.yml`.

To try a live input without a camera, publish GStreamer test bars:

```sh
gst-launch-1.0 videotestsrc is-live=true ! video/x-raw,format=BGRx,width=1280,height=720 \
  ! pipewiresink mode=provide 'stream-properties=props,media.class=Video/Source,node.name=test-bars'
```

Then choose "test-bars" as a surface's source in the editor.

On Windows and macOS, cameras and capture cards (and virtual cameras such
as OBS's) are listed under "Cameras" in a surface's source menu. macOS asks
for permission the first time one is opened; if it was refused, allow
Blotter in System Settings → Privacy & Security → Camera. With
`BLOTTER_TEST_CAMERA=1` set, a synthetic "Test camera" is offered on every
platform, so you can try camera sources without opening a real one.

Blotter autosaves continuously. Launched with no arguments, it resumes the
last session, unsaved changes included, and reopens the output on the same
monitor. That way an unattended show survives a crash or power cut. Use
`--fresh` to start with an empty project instead.

Tick "Start at login" (under Output) to have Blotter start when you log
in, resume the last show on the same projector, and start again by itself
if it ever crashes. For a machine that runs a show on its own, set it to
log in automatically too. Closing Blotter normally stops it until the next
login. (Under the hood this runs `blotter --supervise`.)

Useful options: `--project show.blotter` opens a project, `--pipewire NODE` puts a
PipeWire source on the first surface, `--output N` opens the fullscreen output
on monitor N, and `--gles` forces OpenGL ES 3.0. `--help` lists them all,
including the smoke-test options CI uses. In the output window, Esc closes it.

## Android

`packaging/android/build-apk.sh dist arm64-v8a` builds an APK with the
Android SDK, NDK and a JDK (no Gradle; add `x86_64` for the emulator, and
`rustup target add aarch64-linux-android x86_64-linux-android` first).

The editor runs on the device's screen, and the projector output goes to
a second display by itself: HDMI or USB-C (on devices with video out) or
wireless casting. Projects open and save through Android's file picker,
wherever you keep them (on the device, a USB stick, or cloud storage).
Images and videos chosen in the picker are copied into Blotter's own
storage, so a show never depends on a file that might move. Videos play
on Android's own decoders (H.264, H.265, VP8, VP9 and AV1, as the device
supports), with the same speed, start, end and loop settings. Built-in
sources, scenes, OSC and the phone remote work as on the desktop, and it
resumes the last session. The output keeps going while Blotter is in the
background or the file picker is open, and so do OSC and the phone remote
while a second display is connected. Back closes menus and prompts, as
Escape does on the desktop. Cameras are live inputs: the built-in ones,
and USB webcams and HDMI capture cards on devices that support them
(mostly Android 14 and later). Blotter asks for the camera permission the
first time a camera is shown. Android may stop cameras while Blotter is in
the background; they come back by themselves.

## Show control

In the editor (outside text fields): 1 to 9 recall the first nine scenes,
Page Down / Page Up step through them, B toggles the blackout, and R
restarts every video from its start point, all in step. MIDI
controllers are bound with "Learn" under Remote control.

OSC is off until "OSC on UDP port" is ticked (port 9000 by default).
Numbers count from 1 (surfaces as listed in the editor, top first) and
names match case-insensitively.

| Address | Arguments | |
|---|---|---|
| `/blotter/scene` | number or name, optional fade seconds | change scene |
| `/blotter/scene/next`, `/blotter/scene/previous` | | step through the scenes |
| `/blotter/master` | 0..1 | master level |
| `/blotter/blackout` | 1 or 0; none toggles | blackout |
| `/blotter/fade` | seconds | fade time for scene changes |
| `/blotter/surface/<number or name>/opacity` | 0..1 | |
| `/blotter/surface/<number or name>/visible` | 1 or 0 | |
| `/blotter/video/restart` | | restart every video together |
| `/blotter/cycle` | 1 or 0; none toggles | automatic scene changes |

### Phone remote

Tick "Phone remote on port" under Remote control and scan the QR code with
a phone or tablet on the same network (Android or iPhone, any browser;
nothing to install). The remote has the scenes, next/previous, blackout,
the cycle, the master level, restart videos, and each surface's opacity and
visibility, with its source status. The link contains an access code, so
others on a shared Wi-Fi can't take over the show; "New access code" locks
out phones that have the old link. It is plain HTTP, meant for the show's
own network. If the phone can't connect, check that the computer's
firewall allows the port (8765 by default).

## Sources that drop out

A dot by each surface shows whether its source is live (green), starting
(amber) or lost (red, with the reason on hover). "When lost" under the
source chooses what the surface shows meanwhile: the last picture, black,
or another source such as a logo image. Blotter reconnects by itself:
PipeWire sources and cameras come back when they reappear (or when
PipeWire restarts), and files and cameras that failed are tried again
every 10 seconds.

## Layout

| Crate | Role |
|---|---|
| `blotter-core` | Project model and commands (undo/redo, serializable) |
| `blotter-input` | Video inputs on background threads: PipeWire, cameras, images, video files |
| `blotter-render` | OpenGL 3.3 / GLES 3.0 renderer |
| `blotter-ui` | egui editor; emits commands, never touches GL |
| `blotter` | The executable: windows, GL context, event loop |

Design decisions and their reasons are in [docs/decisions.md](docs/decisions.md);
the feature roadmap is in [docs/features.md](docs/features.md).

## License

Blotter is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [LICENSE](LICENSE).
