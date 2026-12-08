//! Video inputs. Each backend runs on its own thread and hands the newest
//! frame to the render thread through [`Inputs`].
//!
//! Backends: PipeWire (Linux), cameras (Android's camera API on Android;
//! GStreamer on Windows and macOS, with the `video` feature), still images,
//! and video files (GStreamer, with the `video` feature; Android's own
//! decoders on Android). Planned: Syphon, Spout, NDI.
//!
//! Frames are copied into CPU memory for now. Zero-copy GPU import (DMA-BUF,
//! IOSurface, D3D11 shared handles) will be added per platform.

#[cfg(target_os = "android")]
mod camera_android;
#[cfg(all(feature = "video", not(target_os = "android")))]
mod camera_gst;
mod images;
#[cfg(target_os = "linux")]
mod pipewire;
mod video;
#[cfg(target_os = "android")]
mod video_android;
#[cfg(target_os = "android")]
mod yuv;

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

pub use images::MAX_SIZE as MAX_IMAGE_SIZE;

/// For each file a project uses (keyed by the path stored in the project),
/// the places to look for it, in order.
pub type WantedFiles = std::collections::BTreeMap<PathBuf, Vec<PathBuf>>;

/// How a video file plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackSettings {
    /// 1 is normal speed.
    pub speed: f64,
    /// Seconds.
    pub start: f64,
    /// Seconds; `None` is the end of the file.
    pub end: Option<f64>,
    /// Loop, or play once and hold the last frame.
    pub looping: bool,
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            speed: 1.0,
            start: 0.0,
            end: None,
            looping: true,
        }
    }
}

/// Video files to play: like [`WantedFiles`], with how each plays.
pub type WantedVideos = std::collections::BTreeMap<PathBuf, (Vec<PathBuf>, PlaybackSettings)>;
use std::sync::{Arc, Mutex};

/// Byte order of a 4-byte-per-pixel frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Rgba,
    Bgra,
    /// RGB with an unused fourth byte.
    Rgbx,
    /// BGR with an unused fourth byte.
    Bgrx,
}

impl PixelFormat {
    /// Red and blue are swapped relative to RGBA.
    pub fn is_bgr(self) -> bool {
        matches!(self, Self::Bgra | Self::Bgrx)
    }

    /// The fourth byte is not alpha.
    pub fn is_opaque(self) -> bool {
        matches!(self, Self::Rgbx | Self::Bgrx)
    }
}

/// One video frame, tightly packed: rows are `width * 4` bytes, top row first.
#[derive(Clone, Debug)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

/// A video source that can be selected, as offered by a backend.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceInfo {
    /// Stable identifier within its backend (PipeWire: `node.name`).
    pub name: String,
    /// Human-readable label.
    pub description: String,
}

/// Which input a frame belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum InputKey {
    /// A PipeWire node, by `node.name`.
    PipeWire(String),
    /// A camera or capture card, by its id (Android's camera id; on
    /// Windows and macOS, the id GStreamer's device gives).
    Camera(String),
    /// An image file, by the path stored in the project.
    Image(PathBuf),
    /// A video file, by the path stored in the project.
    Video(PathBuf),
}

#[derive(Default)]
struct State {
    pipewire_sources: Vec<SourceInfo>,
    camera_sources: Vec<SourceInfo>,
    /// Connected to the PipeWire daemon.
    pipewire_running: bool,
    frames: HashMap<InputKey, VideoFrame>,
    /// Why a source has no picture.
    errors: HashMap<InputKey, String>,
}

type Waker = Arc<dyn Fn() + Send + Sync>;

/// State shared between backend threads and the render thread.
#[derive(Clone)]
pub(crate) struct Shared {
    state: Arc<Mutex<State>>,
    wake: Waker,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A panicking backend thread must not take the renderer down with it.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands over a new frame. A frame means the source works again, so it
    /// clears the source's error.
    pub(crate) fn publish_frame(&self, key: InputKey, frame: VideoFrame) {
        let mut state = self.lock();
        state.errors.remove(&key);
        state.frames.insert(key, frame);
        drop(state);
        (self.wake)();
    }

    pub(crate) fn set_error(&self, key: &InputKey, error: Option<String>) {
        let mut state = self.lock();
        let changed = state.errors.get(key) != error.as_ref();
        match error {
            Some(e) => state.errors.insert(key.clone(), e),
            None => state.errors.remove(key),
        };
        drop(state);
        if changed {
            (self.wake)();
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn set_pipewire_running(&self, running: bool) {
        self.lock().pipewire_running = running;
        (self.wake)();
    }

    #[cfg_attr(not(any(target_os = "android", feature = "video")), allow(dead_code))]
    pub(crate) fn set_camera_sources(&self, sources: Vec<SourceInfo>) {
        let mut state = self.lock();
        if state.camera_sources != sources {
            state.camera_sources = sources;
            drop(state);
            (self.wake)();
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn set_pipewire_sources(&self, mut sources: Vec<SourceInfo>) {
        sources.sort();
        self.lock().pipewire_sources = sources;
        (self.wake)();
    }
}

/// Owns the input backends.
pub struct Inputs {
    shared: Shared,
    images: images::Loader,
    videos: video::Players,
    #[cfg(target_os = "linux")]
    pipewire: Option<pipewire::Backend>,
    #[cfg(target_os = "android")]
    cameras: camera_android::Cameras,
    #[cfg(all(feature = "video", not(target_os = "android")))]
    cameras: camera_gst::Cameras,
}

impl Inputs {
    /// Starts the backends available on this platform. `wake` is called from
    /// backend threads when a new frame or a source-list change arrives.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Shared {
            state: Arc::default(),
            wake: Arc::new(wake),
        };
        #[cfg(target_os = "linux")]
        let pipewire = match pipewire::Backend::start(shared.clone()) {
            Ok(b) => Some(b),
            Err(e) => {
                log::warn!("PipeWire input unavailable: {e}");
                None
            }
        };
        Self {
            images: images::Loader::start(shared.clone()),
            videos: video::Players::start(shared.clone()),
            #[cfg(target_os = "android")]
            cameras: camera_android::Cameras::start(shared.clone()),
            #[cfg(all(feature = "video", not(target_os = "android")))]
            cameras: camera_gst::Cameras::start(shared.clone()),
            shared,
            #[cfg(target_os = "linux")]
            pipewire,
        }
    }

    /// Whether PipeWire is running and connected. Always false on other
    /// platforms.
    pub fn pipewire_running(&self) -> bool {
        self.shared.lock().pipewire_running
    }

    /// PipeWire video sources currently on the graph. Empty on other platforms.
    pub fn pipewire_sources(&self) -> Vec<SourceInfo> {
        self.shared.lock().pipewire_sources.clone()
    }

    /// Sets which PipeWire sources to stream from (by `node.name`). Streams
    /// for other sources are closed. A source that is not on the graph yet
    /// is connected when it appears.
    pub fn set_pipewire_wanted(&self, names: BTreeSet<String>) {
        #[cfg(target_os = "linux")]
        if let Some(b) = &self.pipewire {
            b.set_wanted(names);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = names;
    }

    /// Cameras and capture cards that can be selected: on Android, Windows
    /// and macOS. Empty on Linux, where they come through PipeWire.
    pub fn camera_sources(&self) -> Vec<SourceInfo> {
        self.shared.lock().camera_sources.clone()
    }

    /// Sets which cameras to stream (by id), and whether Blotter may use
    /// cameras (Android's permission; elsewhere the system asks by itself).
    pub fn set_cameras_wanted(&self, ids: BTreeSet<String>, permitted: bool) {
        #[cfg(target_os = "android")]
        self.cameras.set_wanted(ids, permitted);
        #[cfg(all(feature = "video", not(target_os = "android")))]
        {
            let _ = permitted;
            self.cameras.set_wanted(ids);
        }
        #[cfg(not(any(feature = "video", target_os = "android")))]
        {
            let _ = permitted;
            for id in ids {
                let why = "this build of Blotter has no camera support".to_owned();
                self.shared.set_error(&InputKey::Camera(id), Some(why));
            }
        }
    }

    /// Sets which images to load. Each is delivered once as a frame, and
    /// again whenever its file changes.
    pub fn set_images_wanted(&self, wanted: WantedFiles) {
        self.images.set_wanted(wanted);
    }

    /// Sets which video files to play, and how. Players for other files are
    /// stopped; changed settings apply to a running player at once.
    pub fn set_videos_wanted(&self, wanted: WantedVideos) {
        self.videos.set_wanted(wanted);
    }

    /// Restarts every video from its start point, all together.
    pub fn restart_videos(&self) {
        self.videos.restart();
    }

    /// Why a source has no picture (missing, unreadable, unsupported, a
    /// PipeWire stream error). Cleared by the next frame.
    pub fn error(&self, key: &InputKey) -> Option<String> {
        self.shared.lock().errors.get(key).cloned()
    }

    /// Takes the newest unseen frame of every source that has one.
    pub fn take_frames(&self) -> HashMap<InputKey, VideoFrame> {
        std::mem::take(&mut self.shared.lock().frames)
    }
}

/// Copies `height` rows of `row_bytes` from a buffer with `stride` bytes per row.
/// Returns `None` if the buffer is too small.
#[cfg_attr(not(any(target_os = "linux", feature = "video")), allow(dead_code))]
pub(crate) fn pack_rows(
    src: &[u8],
    row_bytes: usize,
    stride: usize,
    height: usize,
) -> Option<Vec<u8>> {
    if height == 0 || stride < row_bytes || src.len() < stride * (height - 1) + row_bytes {
        return None;
    }
    let mut out = Vec::with_capacity(row_bytes * height);
    for row in 0..height {
        out.extend_from_slice(&src[row * stride..row * stride + row_bytes]);
    }
    Some(out)
}
