//! Video inputs. Each backend runs on its own thread and hands the newest
//! frame to the render thread through [`Inputs`].
//!
//! Backends: PipeWire (Linux) and still images. Planned: Syphon, Spout, NDI,
//! video files.
//!
//! Frames are copied into CPU memory for now. Zero-copy GPU import (DMA-BUF,
//! IOSurface, D3D11 shared handles) will be added per platform.

mod images;
#[cfg(target_os = "linux")]
mod pipewire;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub use images::{MAX_SIZE as MAX_IMAGE_SIZE, Wanted as WantedImages};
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
    /// An image file, by the path stored in the project.
    Image(PathBuf),
}

#[derive(Default)]
struct State {
    pipewire_sources: Vec<SourceInfo>,
    frames: HashMap<InputKey, VideoFrame>,
    image_errors: HashMap<PathBuf, String>,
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

    pub(crate) fn publish_frame(&self, key: InputKey, frame: VideoFrame) {
        self.lock().frames.insert(key, frame);
        (self.wake)();
    }

    pub(crate) fn set_image_error(&self, key: &Path, error: Option<String>) {
        let mut state = self.lock();
        let changed = state.image_errors.get(key) != error.as_ref();
        match error {
            Some(e) => state.image_errors.insert(key.to_owned(), e),
            None => state.image_errors.remove(key),
        };
        drop(state);
        if changed {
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
    #[cfg(target_os = "linux")]
    pipewire: Option<pipewire::Backend>,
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
            shared,
            #[cfg(target_os = "linux")]
            pipewire,
        }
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

    /// Sets which images to load. Each is delivered once as a frame, and
    /// again whenever its file changes.
    pub fn set_images_wanted(&self, wanted: WantedImages) {
        self.images.set_wanted(wanted);
    }

    /// Why an image (by the path stored in the project) has no picture.
    pub fn image_error(&self, key: &Path) -> Option<String> {
        self.shared.lock().image_errors.get(key).cloned()
    }

    /// Takes the newest unseen frame of every source that has one.
    pub fn take_frames(&self) -> HashMap<InputKey, VideoFrame> {
        std::mem::take(&mut self.shared.lock().frames)
    }
}
