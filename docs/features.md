# Blotter feature roadmap

Blotter connects **inputs** (where pixels come from) to **surfaces** (shapes
fitted to real objects) on **outputs** (projectors).

## Who it's for

The reference user sets up mapping at multi-night festivals. Most of the time
the mapping runs unattended for hours. Sometimes they play with it live. One
projector is the common case.

That leads to two priorities on top of the mapping tools themselves:

- **Unattended reliability.** After a crash, a power cut or a reboot, Blotter
  comes back by itself with the same project on the same projector. Inputs
  that drop out reconnect when they return.
- **Live fiddling.** Scenes to switch between, playable from a keyboard, MIDI,
  OSC or a phone, without risk of wrecking the mapping by accident.

**Out of scope:** effects and generators, timelines, DMX/LED pixel mapping,
and camera-based auto-calibration.

## Milestone 1: mapping core

1. ✅ **Project files.** Open, save and save as, with atomic writes. The current
   state is autosaved continuously, and Blotter resumes from it at launch,
   including the output window on the same monitor.
2. ✅ **Mesh warp.** A grid of up to 33×33 control points that bends a
   surface smoothly (Catmull-Rom) or in straight segments, for rounded and
   uneven surfaces. A plain quad is the 2×2 case.
3. ✅ **Polygon surfaces and masks.** Each surface has any number of
   polygon masks with soft edges. A mask either hides what is inside it or
   shows only what is inside it, which gives a surface any outline. New
   surfaces can start as a quad, triangle or circle.
4. ✅ **Input region.** Each surface shows a chosen region of its source, so one
   video can span many surfaces (for example, the windows of a building).
   The region is any convex quad, so it can also straighten a skewed source.
5. ✅ **Layers.** Order, opacity, blend modes (normal, add, multiply, screen),
   hide, solo and lock. Lock protects the mapping (corners, mesh, masks,
   input region); source, opacity and blend stay adjustable live.
6. ✅ **Built-in sources.** Solid colour, image, looping video file, and the
   test pattern. Images (PNG, JPEG, WebP, BMP) reload when the file
   changes. Media files are found next to the project file if it moved.
   Video files loop seamlessly, through GStreamer (Android's own decoders
   on Android).
   A fast HAP decoder is planned for VJ-style content.
7. ✅ **Colour per surface.** Brightness, contrast, saturation, gamma and tint.
8. ✅ **Editing aids.** Snapping, arrow-key nudging with a fine mode, editor
   zoom/pan, outlines and a selection highlight on the projector while
   editing, and a grid test pattern.

## Milestone 2: festival use

1. ✅ **Show mode.** Locks the mapping against accidental edits and hides
   editing overlays on the projector, while scenes stay playable.
2. ✅ **Scenes.** Snapshots of which source each surface shows, plus
   visibility, opacity and colour. Crossfade between scenes, and cycle
   through them automatically on a timer for unattended variety.
3. ✅ **Live control.** Keyboard shortcuts, MIDI and OSC to trigger scenes and
   adjust levels.
4. ✅ **Remote control.** From a phone or tablet over the network. Built as
   a web page Blotter serves (scan a QR code), so it works on Android and
   iPhone with nothing to install; see decisions.md for why not a native
   app.
5. ✅ **Groups.** Move, scale or rotate several surfaces together, for when a
   projector gets bumped.
6. ✅ **Playback controls.** Speed, in/out points, loop modes and synced starts
   for video files.
7. ✅ **Robust inputs.** Status indicators, automatic reconnection, and a
   choice of what to show when a source drops (last frame, black, or
   fallback source).
8. ✅ **Start at login.** One checkbox; Blotter then restarts itself after a
   crash, resuming the autosaved session.

## Milestone 3: inputs everywhere

- ✅ Cameras and capture cards on Windows and macOS, through GStreamer
  (on Linux they come through PipeWire)
- Syphon (macOS), Spout (Windows)
- NDI (all platforms), on hold until its SDK licence is checked against
  the GPL
- Zero-copy GPU import (DMA-BUF on Linux, IOSurface on macOS, D3D11 shared
  textures on Windows), keeping the copy path as a fallback
- Android build (started: the editor, built-in sources, the output on a
  second display, files through the system picker, video files, and
  cameras including USB capture cards work)

## Later

- Multiple projectors, with per-output keystone/mesh warp and edge blending
- 3D model-based mapping
