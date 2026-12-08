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
| macOS arm64 | Wanted | Built as a universal app, so Intel Macs too |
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
blotter-input   video input backends, each on its own thread
blotter-render  GL renderer: reads the model, draws warped surfaces
blotter-ui      egui editor: reads the model, emits Commands, never touches GL state
blotter         the binary: windows, event loop, mode selection
```

- **One GL context, many windows.** The editor window and each fullscreen
  output window have their own surface, and the single context is made current
  on whichever window is drawing. Textures, including live video, are uploaded
  once and drawn everywhere. Outputs wait for vblank; the editor does not.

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

## Surfaces and warping

- A surface's four **corners** define a perspective map (a homography) from
  its local unit square onto the output.
- Its **mesh** is a grid of control points in that local square. The four
  corner points are fixed; the corners above place them. So moving a corner
  carries the whole mesh along in perspective, and an unbent mesh of any size
  renders exactly like a plain perspective quad.
- Mesh points are joined by Catmull-Rom curves, which pass through every
  point, so what you drag is where the image goes. Linear interpolation is
  the alternative. Bézier meshes with separate tangent handles were rejected:
  they double the handles to manage for little extra control.
- Rendering tessellates the mesh (up to 16 cells per span), caches the
  vertices per surface, and applies the corner homography in the vertex
  shader. Texturing stays perspective-correct inside every cell.

### Masks

- Mask points live in the surface's texture space, so a mask stays on the
  same part of the image (and the same part of the physical object) when
  corners or mesh points move. On screen, mask edges bend with the mesh.
- A polygon surface is an ordinary surface with "show only inside" masks.
  There is no separate polygon surface type, so every surface keeps the same
  warp tools.
- Each masked surface gets a 1024² RG8 mask texture, rebuilt only when its
  masks change. R is the union of show-only masks; G is the product of the
  hide masks' complements. Polygons are filled with the stencil even-odd
  trick (any shape, concave or self-intersecting), then softened with a
  separable Gaussian blur. The surface shader multiplies alpha by R·G.
- Dragging a mask point on screen is inverted back to texture space through
  the corner homography and then the mesh (Newton's method).

### Input region

- Each surface has an input quad in source coordinates (default: the whole
  frame). Its homography maps the surface's texture space to the source and
  is applied per pixel in the fragment shader, so a perspective region
  samples exactly.
- Masks stay in texture space, before the input region. A mask cut around a
  physical object stays put when the region changes.
- In the editor's Input mode the preview shows the whole source instead of
  the output, with every surface's region that uses it.
- Corners of the output quad and of the input quad are both kept convex
  (drags stop at the fold, and commands refuse a fold): a folded quad has no
  sensible perspective map.

### Layers

- Surfaces draw in list order, later on top. Hide, solo and lock are saved
  with the project and undoable, so a restart comes back exactly as left.
- Blend modes are fixed-function GL blending, with no extra passes or
  framebuffer copies (which matters on Pi-class GPUs). The shader outputs
  premultiplied colour: normal is `ONE, ONE_MINUS_SRC_ALPHA`, add is
  `ONE, ONE`, screen is `ONE, ONE_MINUS_SRC_COLOR`. For multiply it outputs
  `mix(1, colour, alpha)` with `ZERO, SRC_COLOR`.
- Blending happens on the stored (gamma-encoded) values, like most video
  software, not in linear light.
- Lock is enforced by the editor, not by commands, so undo always works and
  future live controls (MIDI, OSC) can still change looks.

### Built-in sources

- **Solid colour** is a shader uniform: no texture.
- **Images** decode on a worker thread with the `image` crate (PNG, JPEG,
  WebP, BMP) and arrive through the same path as video frames. Images
  larger than 4096 px are scaled down, the texture limit of the Raspberry
  Pi 4. The worker checks every 2 s, so a re-exported file reloads by
  itself and a missing one (a USB stick not mounted yet) appears when it
  can.
- Paths are stored as chosen. To find them on another machine Blotter also
  looks next to the project file, by relative path and then by file name.
  So a show folder with its media can be copied anywhere.
- **Video files** play through GStreamer (`playbin`, audio off, into an
  appsink delivering RGBA-family frames in real time). Chosen over FFmpeg
  bindings for its hardware decoders on every platform (V4L2 on the Pi,
  VA-API, VideoToolbox, D3D11) and its built-in clock, seeking and rate
  control, which the playback controls of milestone 2 need. The cost is
  shipping the GStreamer runtime on macOS and Windows.
- Loops are seamless: after preroll the player switches to segment seeks,
  so the demuxer announces the end early and the next pass is queued
  before the last frame plays. Files that refuse segment seeks fall back to
  restarting at end of stream.
- Decoded YUV is converted to RGBA on the CPU (`videoconvert`, one thread
  per core) and copied like other frames. Converting in the shader, then
  zero-copy DMA-BUF import, are the planned speed-ups, important for the
  Pi.
- Video is a cargo feature (`video`, on by default), so Blotter still
  builds where GStreamer is not installed.
- **Windows package:** CI installs the official MSVC GStreamer and builds
  a zip with only what playback needs: `packaging/windows/package.py`
  copies a short list of plugins and follows DLL imports to the libraries
  they use. Blotter notices the `gstreamer-1.0` plugin folder next to its
  executable and points GStreamer there, with its own plugin registry, so
  an installed GStreamer is neither needed nor mixed in. CI smoke-tests
  the package itself on Mesa's software OpenGL, and `v*` tags attach it
  to a draft release.
- **macOS app:** the same idea. CI installs the official universal
  GStreamer framework (not Homebrew's, whose libraries point into
  `/opt/homebrew`), builds Blotter for Apple Silicon and Intel and joins
  them with `lipo` into one universal binary, one download for every Mac.
  `packaging/macos/package.py` copies the plugins and the libraries their
  load commands name into `Blotter.app/Contents/Frameworks`, rewrites the
  paths to `@rpath`, and checks that nothing points at the installed
  framework. The plugins go in `Contents/PlugIns`, since codesign rejects
  plain folders inside `Frameworks`. CI moves the installed framework away and smoke-tests the app, and the
  Intel half under Rosetta.
- The app is ad-hoc signed only (Apple Silicon runs nothing unsigned).
  Signing with a Developer ID and notarizing needs a paid Apple developer
  account; until then macOS asks before the first launch. Adding it later
  is a CI step with the certificate in GitHub secrets.
- Planned: a pure-Rust HAP decoder that uploads DXT frames directly
  (`EXT_texture_compression_s3tc`), for the VJ format with almost no CPU
  cost.

### Colour per surface

- Brightness, contrast, saturation, gamma and tint are applied in the
  surface shader, after sampling and before masks and blending, in that
  order: contrast around mid-grey, brightness, saturation (Rec. 709 luma),
  gamma, tint. Defaults change nothing, so there is no separate code path.
- Like opacity and blend, colour is a "look": a locked surface can still be
  colour-corrected live.

### Editing aids

- **Grid** is a source like any other, drawn procedurally in the surface
  shader (anti-aliased with `fwidth`), so it follows mesh warps and masks
  exactly and needs no texture.
- **Snapping** applies while dragging corners and input corners: first to
  the corners of other surfaces, then per axis to their edges and to the
  output or source frame, within 10 screen points. Holding Ctrl (⌘ on
  macOS) turns it off.
- **Nudging** moves the last-touched handle, or the whole selected surface
  after Esc: 1 pixel per arrow press, 10 with Shift, 0.1 with Alt. It goes
  through the same commands as dragging, so it undoes and merges the same
  way. Locked surfaces don't move.
- **Zoom and pan** in the editor are a `View` (offset and scale) applied to
  output corners before the homography, so the preview stays exact at any
  zoom. Wheel zooms around the pointer, middle-drag pans, Fit resets. The
  view is per editor tab and not saved.
- **Projector outlines** draw every drawn surface's outline on the output,
  with the selected one highlighted and its corners marked. Lines are built
  as triangles on the CPU, since wide GL lines aren't in core profiles. The
  switch is off at start and not saved, so a show never starts with
  outlines on the projector.

### Colour

- Blotter writes colours to the window unchanged. GLES under X11 can hand
  out an sRGB framebuffer with encoding on by default, which washed colours
  out. It is turned off with `GL_FRAMEBUFFER_SRGB` where the driver allows
  (`GL_EXT_sRGB_write_control` on GLES).

### Groups

- Several surfaces are selected with Ctrl/⌘-click in the list (or All),
  and get a shared frame: at first the bounding box of their corners.
  Dragging inside it moves them, dragging a corner scales and keystones
  them, Shift-dragging a corner rotates and scales about the centre, and
  the arrow keys nudge them.
- Moving the frame maps the old frame onto the new one with a perspective
  transform, applied to every surface's corners. Each surface is drawn
  through the perspective map of its own corners, and perspective maps
  compose, so the group moves as one picture: mesh bends and masks follow
  exactly. This is the fix for a bumped projector: select all, then pin
  the frame's corners back.
- The frame keeps its shape between drags while the surfaces stay where
  the group put them, so a keystone can be built up corner by corner. If
  they move another way (undo, a single corner), it resets to the
  bounding box.
- Groups are a selection, not saved. A group transform is one command
  (`SetGroupCorners`), all or nothing, refused if it would fold any
  surface.

## Live use

### Show mode

- Show mode locks the whole mapping: geometry, masks, input regions,
  which surfaces exist, their order, and undo (which could change any of
  those). Looks (source, visibility, opacity, blend, colour, solo) stay
  live, as do scenes. The host refuses mapping commands in show mode too
  (`Command::changes_mapping`), so remote control can't get round it.
- Editing aids are hidden on the projector, and New/Open are hidden so the
  show can't be replaced by accident. Leaving show mode needs a
  confirmation.
- It is session state, not part of the project: a relaunch after a crash
  or power cut comes back in show mode. `--show` starts in it, for
  autostart scripts.

### Scenes

- A scene records each surface's look: source, visibility, opacity and
  colour. Never the mapping, so recalling a scene can't move anything,
  and scenes work in show mode. Surfaces added after a scene was saved
  keep their look when it is recalled.
- Recalling gives the surfaces the scene's looks at once (the editor
  shows the new state) and keeps a copy of the old state for the output
  to fade from. The fade draws both states into offscreen textures and
  mixes them, so it is exact whatever the blend modes and overlaps.
  The offscreen textures are freed when no fade is running.
- A fade waits up to 1.5 s for sources that are new in the scene (a video
  file starting) to show a picture, so it doesn't fade through "no
  signal".
- Recalls are live actions, not edits: they don't go on the undo stack
  (a cycling show would bury the edits), but the project counts as
  changed and is autosaved, and the session remembers the active scene.
- The automatic cycle steps through the scenes marked for it, in list
  order or shuffled (never the same scene twice in a row), changing every
  "hold" seconds, fade included. Its settings are part of the project, so
  a show file starts cycling when it is opened.
- Keys 1 to 9 recall the first nine scenes, Page Down and Page Up step
  through them. `--scene` starts in a scene, by number or name.

### Live control

- Master level and blackout darken the finished picture (a black
  overlay), so they work the same whatever is on the surfaces. Blackout
  fades over 0.4 s. The master level is session state and survives a
  restart; blackout deliberately does not.
- MIDI uses `midir` (ALSA on Linux, CoreMIDI, WinMM): every input is
  opened, and controllers plugged in later are found within 2 s. Bindings
  are learned: choose an action, press Learn, move a control. Keys and pads
  fire on press; CC buttons fire when they cross half-way up; faders and
  knobs (master, surface opacity) follow the value. Bindings live in the
  project, with the show they control. MIDI is a cargo feature (`midi`,
  on by default) because ALSA needs its development package on Linux.
- OSC (`rosc`) listens on UDP on every interface, off by default since it
  lets anyone on the network control the show. Its address space is in the
  README. Fader moves from MIDI or OSC merge into one undo step, like a
  drag. Nothing is sent back yet (no feedback to control surfaces).

### Playback controls

- Speed (0.1–4×), start and end points and loop / play once are stored
  with the video source, so scenes can switch between differently
  played versions of a file. They are GStreamer seek parameters: a change
  applies to the running player without reopening the file, and a speed
  change carries on from the current position. Loops stay segment seeks,
  so they remain gapless. Play once holds the last frame.
- Two surfaces showing the same file share one player; the first one's
  playback settings win. Different settings need a copy of the file.
- "Restart videos" (R, MIDI, `/blotter/video/restart`) starts every video
  from its start point on the same frame: all players share one clock;
  they are paused at their start, prerolled (up to 3 s), then given one
  base time 100 ms ahead. Videos of different lengths drift apart again
  as they loop; restarting brings them back.
- Video only: audio is not decoded (the show runs its own sound).
- The video thread is joined on exit: GStreamer threads still seeking
  while the process exits crashed it.

### Robust inputs

- Every live source has a status: live (delivering pictures), starting
  (no picture yet) or lost, with the reason. It shows as a dot in the
  surface list and next to the source. Lost means: PipeWire not running,
  the node not on the graph, a stream error, a file missing, or a file
  that failed to play. A stalled source is not detected: a screen capture
  of a still screen legitimately sends nothing for minutes.
- An error is cleared by the next frame, not by a retry starting, so a
  retry that fails again does not flicker between the fallback and the
  stale picture.
- Each surface chooses what it shows while lost: the last picture (the
  default, and the old behaviour), black, or another source (any source,
  file or live). The fallback goes through the surface's masks, colour
  and input region like the real source, and is kept loaded all the time
  so it is there the moment it is needed. It is a surface setting, not
  part of scenes' looks, and can be changed in show mode.
- Reconnection: the PipeWire thread no longer gives up when the daemon
  is not running at start (an autostarted Blotter can win the race at
  boot) and reconnects within 2 s when it restarts; streams reopen as
  sources reappear. Video files that failed are tried again every 10 s
  as well as when they change on disk. Images were already polled.
- Losses and recoveries are logged at warn/info, the record of an
  unattended night.

### Android build (started)

- `crates/blotter` is now a library with a thin `main.rs`; Android loads
  the same library as `libblotter.so` through `NativeActivity`
  (`android_main`), with winit's `android-native-activity` backend and
  GLES 3.0 through EGL. No Java or Kotlin, and no Gradle: the APK is put
  together by `packaging/android/build-apk.sh` with aapt2, zipalign and
  apksigner from the SDK. CI builds it for arm64 and x86_64.
- Android takes the window away when the app goes to the background, or
  another activity (the file picker) covers it. Blotter autosaves, drops
  only the editor's EGL surface, and keeps running: the GL context stays,
  and the output on a second display (its `Presentation` stays up while
  the activity is stopped) is drawn from `about_to_wait` on a timer, with
  inputs, scenes, OSC and the remote as usual. `resumed` makes the editor's
  surface again. (The first version shut down and restarted from the
  session instead, which blanked the projector whenever the picker opened.)
  If Android ends the process in the background, the next start resumes
  the session as after a crash. A display plugged in while Blotter is in
  the background gets the output when Blotter comes back: Android shows no
  new presentation for a stopped activity.
- The projector output is a second display (HDMI, USB-C, wireless),
  found by `BlotterActivity.java` through `DisplayManager` and shown with a
  `Presentation`; the first presentation display gets the output, with no
  choosing, since devices rarely have more than one. Its `SurfaceView`
  surface comes to Rust through JNI as an `ANativeWindow`, and gets an
  EGL surface from the same context as the editor's. winit can't help:
  on Android it has one window. `surfaceDestroyed` blocks (up to 2 s)
  until the event loop has dropped its EGL surface, as Android requires.
- That needs a little Java (a `NativeActivity` subclass), compiled by
  `build-apk.sh` with `javac` and `d8`: still no Gradle.
- Files go through the system picker (Storage Access Framework), run by
  the same Java class. Projects stay where the user keeps them: the
  project path is the picker's `content://` URI, with lasting permission,
  and Rust reads and writes it through a file descriptor the activity
  opens. Images (and later videos) are copied into the app's own storage
  instead, so the image loader and the future video decoder keep reading
  plain paths, and a show can't lose a file or a permission mid-run.
  The cost is a second copy of each file.
- The picker's request and answer are kept in `android.rs`, outside the
  app state, so an answer still lands if Android ended the process while
  the picker was up.
- The app runs full screen (immersive): the status and navigation bars
  covered the editor's edges.
- Video on Android uses the system's decoders (MediaCodec, through the
  NDK), not GStreamer, which would add about 100 MB and no hardware
  decoding. Each file has a thread: extractor, decoder, then an
  `ImageReader` (the YUV_420_888 layout there is standard, unlike the
  decoder's own buffers), then YUV to RGB on the CPU into the same frames
  every other input makes. Frames are paced on our own clock, which gives
  speed, start and end points, and restarting every video on the same
  moment. A loop is a seek and decoder flush, so there can be a short
  hitch at the loop point, where GStreamer's segment seeks have none.
  Decoding into a GL texture (no CPU copy) is the next step if 4K or
  several HD videos at once turn out too slow.
- Back works as Escape: it closes menus and prompts. With nothing open it
  does nothing, rather than leaving the app mid-show; Home leaves.
- Cameras are a source of their own (`Source::Camera { id }`), not
  PipeWire under another name: the id is Android's camera id. The NDK
  camera API streams into an `ImageReader`, polled for the newest frame
  and converted like video frames. External (UVC) cameras come through the
  same API on devices that support them, which covers USB webcams and HDMI
  capture cards. No rotation is applied: on a tablet in landscape, cameras
  mostly are already, and the input region can fix the rest.
- The camera permission is asked the first time a camera is shown, once
  per run; the answer is checked again after the prompt and on coming back
  from the background (the user may have changed it in the settings).
- Not yet: MIDI (low priority on Android), screen capture of other apps
  (Android asks consent every time it starts, which doesn't suit an
  unattended show), NDI.
- CI signs every APK with the release key, kept in GitHub secrets
  (`RELEASE_KEYSTORE_BASE64`, `RELEASE_STORE_PASSWORD`, `RELEASE_KEY_ALIAS`,
  `RELEASE_KEY_PASSWORD`, the same names as spazradio's), so each build
  installs over the last. Builds without the secrets (forks, local builds
  without `ANDROID_KEYSTORE`) get a throwaway key made at build time, and
  can't update a release install.

### Phone remote

- The roadmap said "the same binary in controller mode on Android". A web
  page served by Blotter does the job sooner and better for this use: any
  phone works (iPhones too), there is nothing to install or update, and
  the remote always matches the running version. A native app would add
  an Android build, signing and a store listing for no gain in control.
  The Android build of Blotter itself stays in milestone 3.
- A small HTTP/1.1 server on std's `TcpListener` (one thread per
  connection, at most 32, `Connection: close`), off by default like OSC.
  The page is one embedded HTML file with no external resources; it polls
  `/api/state` every second and posts actions. The state is JSON the
  editor writes each frame it draws; commands reuse the OSC command type,
  so both remotes behave the same.
- Access: a random 10-character code in the link (`k=`), stored in the
  project with the port, so phone bookmarks survive restarts. Requests
  without it get 403. "New access code" revokes old links. No TLS: phones
  would warn about a self-signed certificate, and the threat is someone on
  the venue Wi-Fi, which the code covers.
- The QR code (`qrcode` crate) shows the first link; private LAN
  addresses come before VPN ones, and there's a menu when the computer is
  on several networks. Addresses are looked up again every 5 s.

### Start at login and crash restart

- `--supervise` runs Blotter as a child process and starts it again when
  it dies abnormally (non-zero exit, or a signal other than HUP, INT and
  TERM, which mean someone stopped it). A normal quit ends supervision.
  Doing it in Blotter itself, rather than with systemd or launchd, works
  the same on every platform and needs no admin rights.
- Restarts run without the first run's `--project`, `--scene` and so on,
  so they resume the autosaved session, which holds everything since.
- Failing within 10 s of starting doubles the pause before the next try,
  from 1 s to at most 30 s: at boot the display may not be ready yet.
- "Start at login" writes the platform's per-user autostart entry
  (XDG autostart file, LaunchAgent, or the HKCU `Run` key) pointing at
  the running executable with `--supervise`. No arguments otherwise, so
  it resumes the last session.

## Video input

### PipeWire (implemented)

- One thread runs a PipeWire main loop. It watches the registry for
  `Video/Source` nodes and keeps one input stream open for each source that a
  surface uses and that is on the graph.
- Sources are identified by `node.name`, which survives restarts. Node ids do not.
- **Safety rule: never auto-link to a default source.** A stream is only
  connected when its named target is present, and it sets
  `node.dont-fallback` and `node.dont-reconnect`. Without that, the session
  manager may link an input stream to the default video source, which is
  usually a webcam.
- **Current data path:** shared-memory buffers (BGRx/BGRA/RGBx/RGBA). Each
  frame is copied to tightly packed rows and uploaded with `glTexSubImage2D`.
  This works with every producer. Zero-copy DMA-BUF import
  (`EGL_EXT_image_dma_buf_import`) comes next; the copy path remains as the
  fallback.

### Cameras on Windows and macOS (implemented)

- Through GStreamer, which the packages already bundle: its device monitor
  lists `Video/Source` devices (Media Foundation on Windows, AVFoundation
  on macOS, virtual cameras included), and each camera a project shows
  gets a pipeline of the device's own source, `videoconvert` and an
  appsink, like video files. The extra plugins are `mediafoundation` and
  `applemedia`.
- Cameras use the existing `Source::Camera { id }`. The id is the device
  path (Windows) or AVFoundation's unique id (macOS), which survive
  replugging and restarts; the name is the fallback.
- The list is read every 2 s. A camera that is unplugged shows "not
  connected" and opens again when it is back; one that fails is retried
  every 10 s.
- On Linux this backend lists nothing: cameras come through PipeWire, and
  Blotter never enumerates the machine's cameras itself.
- macOS needs `NSCameraUsageDescription` in Info.plist (without it the app
  is killed when it opens a camera) and asks the user itself.
- **Testing without cameras:** `BLOTTER_TEST_CAMERA=1` adds a synthetic
  "test" camera (`videotestsrc`) on every platform. CI smoke-tests
  `ci/camera-test.blotter` with it on Linux, and on the packaged Windows
  and macOS builds. Real cameras are tested by hand.

## Other dependencies (planned)

| Need | Choice |
|---|---|
| Syphon | Syphon framework built from source, called via `objc2` |
| Spout | Small C shim over SpoutLibrary, called via FFI |
| NDI | On hold. The NDI SDK is proprietary: check its licence against the GPL first (likely route: load a runtime the user installs, never bundle it) |
