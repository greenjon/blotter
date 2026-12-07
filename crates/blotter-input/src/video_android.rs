//! Video files on Android, decoded by the system's own decoders
//! (MediaCodec), so hardware decoding comes free and no GStreamer is
//! bundled.
//!
//! Each file plays on its own thread: the extractor reads the video track,
//! the decoder renders each frame into an `ImageReader`, and the frame is
//! converted from YUV to RGB on the CPU and handed over like any other.
//! Frames are paced against a clock of our own, which is how speed, start
//! and end points, and restarting every video together work. A loop is a
//! seek back to the start point: unlike the GStreamer player, there can be
//! a short hitch at the loop while the decoder catches up.
//!
//! One manager thread starts and stops players as the project changes, and
//! like on the desktop, looks again for missing files, and retries files
//! that failed to play.

use std::collections::BTreeMap;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use ndk::media::image_reader::{AcquireResult, Image, ImageFormat, ImageReader};
use ndk::media::media_codec::{
    DequeuedInputBufferResult, DequeuedOutputBufferInfoResult, MediaCodec, MediaCodecDirection,
};
use ndk::media::media_format::MediaFormat;
use ndk_sys as ffi;

use crate::{InputKey, PixelFormat, PlaybackSettings, Shared, VideoFrame, WantedVideos};

/// How often missing or failed files are checked again.
const POLL: Duration = Duration::from_secs(2);
/// How often a file that failed to play is tried again.
const RETRY: Duration = Duration::from_secs(10);
/// How often the manager looks at its players.
const TICK: Duration = Duration::from_millis(50);
/// Lead time before players restarted together start, so they all can.
const START_LEAD: Duration = Duration::from_millis(150);
/// The longest a player sleeps before looking at its controls again.
const NAP: Duration = Duration::from_millis(20);

enum Message {
    Wanted(WantedVideos),
    Restart,
}

pub(crate) struct Players {
    tx: Option<mpsc::Sender<Message>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Players {
    pub(crate) fn start(shared: Shared) -> Self {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("blotter-video".into())
            .spawn(move || run(&shared, &rx));
        let thread = spawned
            .inspect_err(|e| log::error!("could not start the video thread: {e}"))
            .ok();
        Self {
            tx: Some(tx),
            thread,
        }
    }

    fn send(&self, msg: Message) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(msg);
        }
    }

    pub(crate) fn set_wanted(&self, wanted: WantedVideos) {
        self.send(Message::Wanted(wanted));
    }

    pub(crate) fn restart(&self) {
        self.send(Message::Restart);
    }
}

impl Drop for Players {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A file's identity on disk, to notice when it changes.
#[derive(PartialEq)]
struct FileState {
    path: PathBuf,
    modified: Option<SystemTime>,
}

impl FileState {
    fn of(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            modified: std::fs::metadata(path).and_then(|m| m.modified()).ok(),
        }
    }
}

enum Slot {
    Playing(Player),
    /// Not playable as it is; tried again when the file changes, or after
    /// [`RETRY`].
    Failed(FileState, Instant),
}

fn run(shared: &Shared, rx: &mpsc::Receiver<Message>) {
    let mut wanted = WantedVideos::new();
    let mut slots: BTreeMap<PathBuf, Slot> = BTreeMap::new();
    let mut last_check: Option<Instant> = None;
    loop {
        let mut changed = false;
        let mut restart = false;
        let mut handle = |msg| match msg {
            Message::Wanted(w) => {
                wanted = w;
                changed = true;
            }
            Message::Restart => restart = true,
        };
        match rx.recv_timeout(TICK) {
            Ok(msg) => handle(msg),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(msg) = rx.try_recv() {
            handle(msg);
        }
        if changed {
            slots.retain(|key, _| wanted.contains_key(key));
            shared.lock().errors.retain(|key, _| match key {
                InputKey::Video(path) => wanted.contains_key(path),
                _ => true,
            });
            for (key, slot) in &mut slots {
                if let (Slot::Playing(p), Some((_, settings))) = (slot, wanted.get(key)) {
                    p.control().settings = *settings;
                }
            }
        }

        if changed || last_check.is_none_or(|t| t.elapsed() >= POLL) {
            last_check = Some(Instant::now());
            for (key, (candidates, settings)) in &wanted {
                start_if_needed(shared, key, candidates, *settings, &mut slots);
            }
        }

        if restart {
            // Every player starts its start point at the same moment.
            let at = Instant::now() + START_LEAD;
            for slot in slots.values() {
                if let Slot::Playing(p) = slot {
                    p.control().restart_at = Some(at);
                }
            }
            log::info!("videos restarted together");
        }

        for (key, slot) in &mut slots {
            if let Slot::Playing(player) = slot
                && let Some(e) = player.failure()
            {
                log::warn!("video {} stopped: {e}", player.path.display());
                shared.set_error(&InputKey::Video(key.clone()), Some(e));
                *slot = Slot::Failed(FileState::of(&player.path), Instant::now());
            }
        }
    }
}

fn start_if_needed(
    shared: &Shared,
    key: &Path,
    candidates: &[PathBuf],
    settings: PlaybackSettings,
    slots: &mut BTreeMap<PathBuf, Slot>,
) {
    let input = InputKey::Video(key.to_owned());
    let Some(path) = candidates.iter().find(|p| p.is_file()) else {
        slots.remove(key);
        shared.set_error(&input, Some(format!("not found: {}", key.display())));
        return;
    };
    match slots.get(key) {
        Some(Slot::Playing(p)) if p.path == *path => return,
        Some(Slot::Failed(f, at)) if *f == FileState::of(path) && at.elapsed() < RETRY => return,
        _ => {}
    }
    log::info!("playing video {}", path.display());
    let player = Player::start(shared.clone(), input, path, settings);
    slots.insert(key.to_owned(), Slot::Playing(player));
}

/// What the manager tells a player.
struct Control {
    settings: PlaybackSettings,
    /// Start again from the start point at this moment.
    restart_at: Option<Instant>,
}

/// A player thread, stopped when dropped.
struct Player {
    path: PathBuf,
    control: Arc<Mutex<Control>>,
    stop: Arc<AtomicBool>,
    failed: Arc<Mutex<Option<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Player {
    fn start(shared: Shared, key: InputKey, path: &Path, settings: PlaybackSettings) -> Self {
        let control = Arc::new(Mutex::new(Control {
            settings,
            restart_at: None,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(Mutex::new(None));
        let thread = {
            let (path, control, stop, failed) = (
                path.to_owned(),
                control.clone(),
                stop.clone(),
                failed.clone(),
            );
            std::thread::Builder::new()
                .name("blotter-player".into())
                .spawn(move || {
                    if let Err(e) = play(&shared, &key, &path, &control, &stop) {
                        *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    }
                })
        };
        let thread = match thread {
            Ok(t) => Some(t),
            Err(e) => {
                *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
                None
            }
        };
        Self {
            path: path.to_owned(),
            control,
            stop,
            failed,
            thread,
        }
    }

    fn control(&self) -> std::sync::MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn failure(&self) -> Option<String> {
        self.failed.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// An `AMediaExtractor` reading one file's video track.
struct Extractor {
    ptr: NonNull<ffi::AMediaExtractor>,
    // The extractor reads through this descriptor.
    _file: File,
}

impl Extractor {
    /// Opens `path` and selects its first video track, returning its format.
    fn open(path: &Path) -> Result<(Self, MediaFormat), String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        // SAFETY: plain NDK calls; the pointer is checked, and owned by the
        // returned value from here on.
        unsafe {
            let ptr = NonNull::new(ffi::AMediaExtractor_new()).ok_or("no media extractor")?;
            let ex = Self { ptr, _file: file };
            let fd = ex._file.as_raw_fd();
            let status = ffi::AMediaExtractor_setDataSourceFd(ptr.as_ptr(), fd, 0, len as i64);
            if status.0 != 0 {
                return Err("not a video file Android can read".into());
            }
            for track in 0..ffi::AMediaExtractor_getTrackCount(ptr.as_ptr()) {
                let Some(format) =
                    NonNull::new(ffi::AMediaExtractor_getTrackFormat(ptr.as_ptr(), track))
                else {
                    continue;
                };
                let mut format = MediaFormat::from_ptr(format);
                if format.str("mime").is_some_and(|m| m.starts_with("video/")) {
                    ffi::AMediaExtractor_selectTrack(ptr.as_ptr(), track);
                    return Ok((ex, format));
                }
            }
        }
        Err("the file has no video".into())
    }

    fn seek(&self, us: i64) {
        // SAFETY: a valid extractor.
        unsafe {
            ffi::AMediaExtractor_seekTo(
                self.ptr.as_ptr(),
                us,
                ffi::SeekMode::AMEDIAEXTRACTOR_SEEK_PREVIOUS_SYNC,
            );
        }
    }

    /// Reads the next sample into `buf`: its size and time, or None at the
    /// end of the file.
    fn read(&self, buf: &mut [std::mem::MaybeUninit<u8>]) -> Option<(usize, i64)> {
        // SAFETY: a valid extractor, writing at most `buf.len()` bytes.
        unsafe {
            let n = ffi::AMediaExtractor_readSampleData(
                self.ptr.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            );
            let time = ffi::AMediaExtractor_getSampleTime(self.ptr.as_ptr());
            (n >= 0 && time >= 0).then(|| {
                ffi::AMediaExtractor_advance(self.ptr.as_ptr());
                (n as usize, time)
            })
        }
    }
}

impl Drop for Extractor {
    fn drop(&mut self) {
        // SAFETY: owned, and deleted once.
        unsafe {
            ffi::AMediaExtractor_delete(self.ptr.as_ptr());
        }
    }
}

/// Microseconds.
fn us(seconds: f64) -> i64 {
    (seconds * 1e6) as i64
}

/// Where playback is: which file position plays when.
struct Clock {
    /// When the start point plays (or played).
    origin: Instant,
    settings: PlaybackSettings,
}

impl Clock {
    fn start_us(&self) -> i64 {
        us(self.settings.start)
    }

    fn end_us(&self) -> Option<i64> {
        self.settings.end.map(us)
    }

    /// When the frame at `pts` should show.
    fn due(&self, pts: i64) -> Instant {
        let after = (pts - self.start_us()).max(0) as f64 / 1e6 / self.settings.speed.max(0.01);
        self.origin + Duration::from_secs_f64(after)
    }
}

fn play(
    shared: &Shared,
    key: &InputKey,
    path: &Path,
    control: &Mutex<Control>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let (extractor, mut format) = Extractor::open(path)?;
    let mime = format.str("mime").unwrap_or_default().to_owned();
    let (Some(width), Some(height)) = (format.i32("width"), format.i32("height")) else {
        return Err("the video has no size".into());
    };
    let codec = MediaCodec::from_decoder_type(&mime)
        .ok_or_else(|| format!("this device cannot play {mime} video"))?;
    let reader = ImageReader::new(width, height, ImageFormat::YUV_420_888, 3)
        .map_err(|e| format!("cannot make a frame reader: {e:?}"))?;
    let window = reader.window().map_err(|e| format!("{e:?}"))?;
    codec
        .configure(&format, Some(&window), MediaCodecDirection::Decoder)
        .map_err(|e| format!("cannot set up the {mime} decoder: {e:?}"))?;
    codec
        .start()
        .map_err(|e| format!("cannot start the decoder: {e:?}"))?;
    let result = decode(
        shared, key, &extractor, &codec, &reader, control, stop, height,
    );
    let _ = codec.stop();
    result
}

#[allow(clippy::too_many_arguments)]
fn decode(
    shared: &Shared,
    key: &InputKey,
    extractor: &Extractor,
    codec: &MediaCodec,
    reader: &ImageReader,
    control: &Mutex<Control>,
    stop: &AtomicBool,
    height: i32,
) -> Result<(), String> {
    let lock = || control.lock().unwrap_or_else(|e| e.into_inner());
    let mut clock = Clock {
        origin: Instant::now(),
        settings: lock().settings,
    };
    extractor.seek(clock.start_us());
    let mut input_done = false;
    // Played to the end without looping: holding the last frame.
    let mut holding = false;
    let mut last_pts: Option<i64> = None;
    let mut frame_us: i64 = 33_333;
    // BT.709 for HD, BT.601 below, as is usual when a file doesn't say.
    let hd = height >= 720;

    let rewind = |codec: &MediaCodec, clock: &Clock| {
        extractor.seek(clock.start_us());
        let _ = codec.flush();
    };

    while !stop.load(Ordering::Relaxed) {
        // Controls: a restart, or new settings.
        {
            let mut c = lock();
            if let Some(at) = c.restart_at.take() {
                clock.settings = c.settings;
                clock.origin = at;
                drop(c);
                rewind(codec, &clock);
                (input_done, holding, last_pts) = (false, false, None);
            } else if c.settings != clock.settings {
                let new = c.settings;
                drop(c);
                let old = clock.settings;
                if new.start != old.start || new.end != old.end || (holding && new.looping) {
                    clock.settings = new;
                    clock.origin = Instant::now();
                    rewind(codec, &clock);
                    (input_done, holding, last_pts) = (false, false, None);
                } else {
                    // A new speed carries on from where playback is.
                    let now = Instant::now();
                    let played = now.saturating_duration_since(clock.origin).as_secs_f64()
                        * old.speed.max(0.01);
                    clock.settings = new;
                    clock.origin = now - Duration::from_secs_f64(played / new.speed.max(0.01));
                }
            }
        }
        if holding {
            std::thread::sleep(NAP);
            continue;
        }

        // Feed the decoder.
        while !input_done {
            let Ok(DequeuedInputBufferResult::Buffer(mut buffer)) =
                codec.dequeue_input_buffer(Duration::ZERO)
            else {
                break;
            };
            match extractor.read(buffer.buffer_mut()) {
                Some((size, time)) if clock.end_us().is_none_or(|end| time < end) => {
                    codec
                        .queue_input_buffer(buffer, 0, size, time as u64, 0)
                        .map_err(|e| format!("decoder: {e:?}"))?;
                }
                _ => {
                    let eos = ffi::AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM;
                    codec
                        .queue_input_buffer(buffer, 0, 0, 0, eos)
                        .map_err(|e| format!("decoder: {e:?}"))?;
                    input_done = true;
                }
            }
        }

        // Show what is decoded, on time.
        let buffer = match codec.dequeue_output_buffer(Duration::from_millis(10)) {
            Ok(DequeuedOutputBufferInfoResult::Buffer(b)) => b,
            Ok(_) => continue,
            Err(e) => return Err(format!("decoder: {e:?}")),
        };
        let info = *buffer.info();
        let pts = info.presentation_time_us();
        let end_of_stream = info.flags() & ffi::AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM != 0;
        // Frames before the start point only lead up to it.
        let show = info.size() > 0 && pts >= clock.start_us();
        if show {
            if let Some(last) = last_pts
                && pts > last
            {
                frame_us = (pts - last).min(1_000_000);
            }
            last_pts = Some(pts);
            let due = clock.due(pts);
            while Instant::now() < due && !stop.load(Ordering::Relaxed) {
                if lock().restart_at.is_some() {
                    break;
                }
                std::thread::sleep(due.saturating_duration_since(Instant::now()).min(NAP));
            }
        }
        codec
            .release_output_buffer(buffer, show)
            .map_err(|e| format!("decoder: {e:?}"))?;
        if show && let Some(frame) = next_image(reader, stop).and_then(|i| to_rgb(&i, hd)) {
            shared.publish_frame(key.clone(), frame);
        }

        if end_of_stream {
            if clock.settings.looping {
                // The next pass starts where this one ends.
                if let Some(last) = last_pts {
                    clock.origin = clock.due(last + frame_us);
                }
                rewind(codec, &clock);
                (input_done, last_pts) = (false, None);
            } else {
                holding = true;
            }
        }
    }
    Ok(())
}

/// The frame the decoder just rendered into the reader.
fn next_image(reader: &ImageReader, stop: &AtomicBool) -> Option<Image> {
    for _ in 0..50 {
        match reader.acquire_latest_image() {
            Ok(AcquireResult::Image(image)) => return Some(image),
            Ok(_) => {}
            Err(e) => {
                log::warn!("no video frame: {e:?}");
                return None;
            }
        }
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    None
}

/// Converts a YUV 4:2:0 image to RGB, limited range, BT.709 or BT.601.
fn to_rgb(image: &Image, hd: bool) -> Option<VideoFrame> {
    let crop = image.crop_rect().ok()?;
    let (left, top) = (crop.left.max(0) as usize, crop.top.max(0) as usize);
    let width = (crop.right - crop.left).max(0) as usize;
    let height = (crop.bottom - crop.top).max(0) as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let y = image.plane_data(0).ok()?;
    let u = image.plane_data(1).ok()?;
    let v = image.plane_data(2).ok()?;
    let y_row = image.plane_row_stride(0).ok()? as usize;
    let y_px = image.plane_pixel_stride(0).ok()? as usize;
    let c_row = image.plane_row_stride(1).ok()? as usize;
    let c_px = image.plane_pixel_stride(1).ok()? as usize;
    // Fixed point, times 256: (Cr→R, Cb→G, Cr→G, Cb→B).
    let (rv, gu, gv, bu) = if hd {
        (459, 55, 136, 541)
    } else {
        (409, 100, 208, 516)
    };
    let mut data = vec![0u8; width * height * 4];
    for (row, out) in data.chunks_exact_mut(width * 4).enumerate() {
        let (yy, cy) = (top + row, (top + row) / 2);
        for (col, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (yx, cx) = (left + col, (left + col) / 2);
            let luma = i32::from(*y.get(yy * y_row + yx * y_px).unwrap_or(&16));
            let ci = cy * c_row + cx * c_px;
            let cb = i32::from(*u.get(ci).unwrap_or(&128)) - 128;
            let cr = i32::from(*v.get(ci).unwrap_or(&128)) - 128;
            let c = 298 * (luma - 16) + 128;
            px[0] = ((c + rv * cr) >> 8).clamp(0, 255) as u8;
            px[1] = ((c - gu * cb - gv * cr) >> 8).clamp(0, 255) as u8;
            px[2] = ((c + bu * cb) >> 8).clamp(0, 255) as u8;
            px[3] = 255;
        }
    }
    Some(VideoFrame {
        width: width as u32,
        height: height as u32,
        format: PixelFormat::Rgbx,
        data,
    })
}
