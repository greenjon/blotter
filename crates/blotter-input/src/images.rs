//! Still images as sources. A worker thread decodes them, so a large photo
//! never stalls rendering, and keeps watching them: an image that is
//! re-exported is reloaded, and one that is missing (say, on a USB stick that
//! is not mounted yet) is picked up when it appears.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use crate::{InputKey, PixelFormat, Shared, VideoFrame};

/// Larger images are scaled down to fit. Every GLES 3.0 GPU Blotter targets,
/// including the Raspberry Pi 4, supports textures this size.
pub const MAX_SIZE: u32 = 4096;

/// How often wanted images are checked for changes on disk.
const POLL: Duration = Duration::from_secs(2);

/// For each image a project uses (keyed by the path stored in the project),
/// the places to look for it, in order.
pub type Wanted = BTreeMap<PathBuf, Vec<PathBuf>>;

pub(crate) struct Loader {
    tx: mpsc::Sender<Wanted>,
}

impl Loader {
    pub(crate) fn start(shared: Shared) -> Self {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("blotter-images".into())
            .spawn(move || run(&shared, &rx));
        if let Err(e) = spawned {
            log::error!("could not start the image loader: {e}");
        }
        Self { tx }
    }

    pub(crate) fn set_wanted(&self, wanted: Wanted) {
        let _ = self.tx.send(wanted);
    }
}

/// What was last loaded for an image, to notice changes.
#[derive(PartialEq)]
struct Loaded {
    path: PathBuf,
    modified: Option<SystemTime>,
}

fn run(shared: &Shared, rx: &mpsc::Receiver<Wanted>) {
    let mut wanted = Wanted::new();
    let mut loaded: BTreeMap<PathBuf, Loaded> = BTreeMap::new();
    loop {
        match rx.recv_timeout(POLL) {
            Ok(w) => wanted = w,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        // Only the newest wish list matters.
        while let Ok(w) = rx.try_recv() {
            wanted = w;
        }
        loaded.retain(|key, _| wanted.contains_key(key));
        shared
            .lock()
            .image_errors
            .retain(|key, _| wanted.contains_key(key));

        for (key, candidates) in &wanted {
            let Some(path) = candidates.iter().find(|p| p.is_file()) else {
                loaded.remove(key);
                let error = format!("not found: {}", key.display());
                shared.set_image_error(key, Some(error));
                continue;
            };
            let current = Loaded {
                path: path.clone(),
                modified: std::fs::metadata(path).and_then(|m| m.modified()).ok(),
            };
            if loaded.get(key) == Some(&current) {
                continue;
            }
            match decode(path) {
                Ok(frame) => {
                    log::info!("loaded image {}", path.display());
                    shared.set_image_error(key, None);
                    shared.publish_frame(InputKey::Image(key.clone()), frame);
                }
                Err(e) => {
                    log::warn!("could not load image {}: {e}", path.display());
                    shared.set_image_error(key, Some(e));
                }
            }
            // Also after a failure, so a broken file is retried only when it changes.
            loaded.insert(key.clone(), current);
        }
    }
}

fn decode(path: &Path) -> Result<VideoFrame, String> {
    let image = image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    let image = if image.width() > MAX_SIZE || image.height() > MAX_SIZE {
        image.resize(MAX_SIZE, MAX_SIZE, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let rgba = image.into_rgba8();
    Ok(VideoFrame {
        width: rgba.width(),
        height: rgba.height(),
        format: PixelFormat::Rgba,
        data: rgba.into_raw(),
    })
}
