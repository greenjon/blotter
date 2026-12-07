//! Video files, played with GStreamer (`video` feature).
//!
//! Each file gets a `playbin` with audio off, whose video ends in an appsink
//! that hands RGBA-family frames to the renderer in real time. Files loop
//! seamlessly through segment seeks: the demuxer reports the end of the
//! segment early, and the next pass is queued before the last frame plays.
//!
//! One thread manages every player. Like images, missing files are looked
//! for again every couple of seconds, and a file that failed to play is
//! tried again when it changes on disk.

use crate::{InputKey, Shared, WantedFiles};

#[cfg(feature = "video")]
pub(crate) use imp::Players;

#[cfg(not(feature = "video"))]
pub(crate) struct Players {
    shared: Shared,
}

#[cfg(not(feature = "video"))]
impl Players {
    pub(crate) fn start(shared: Shared) -> Self {
        Self { shared }
    }

    pub(crate) fn set_wanted(&self, wanted: WantedFiles) {
        self.shared.lock().errors.retain(|key, _| match key {
            InputKey::Video(path) => wanted.contains_key(path),
            _ => true,
        });
        for key in wanted.into_keys() {
            let error = "this build of Blotter has no video support".to_owned();
            self.shared.set_error(&InputKey::Video(key), Some(error));
        }
    }
}

#[cfg(feature = "video")]
mod imp {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::{Duration, Instant, SystemTime};

    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app as gst_app;
    use gstreamer_video as gst_video;
    use gstreamer_video::prelude::*;

    use super::{InputKey, Shared, WantedFiles};
    use crate::{PixelFormat, VideoFrame, pack_rows};

    /// How often missing or failed files are checked again.
    const POLL: Duration = Duration::from_secs(2);
    /// How often player messages (loop points, errors) are handled. Loop
    /// points are reported ahead of time, so this does not cause gaps.
    const TICK: Duration = Duration::from_millis(20);

    pub(crate) struct Players {
        tx: mpsc::Sender<WantedFiles>,
    }

    impl Players {
        pub(crate) fn start(shared: Shared) -> Self {
            let (tx, rx) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("blotter-video".into())
                .spawn(move || run(&shared, &rx));
            if let Err(e) = spawned {
                log::error!("could not start the video thread: {e}");
            }
            Self { tx }
        }

        pub(crate) fn set_wanted(&self, wanted: WantedFiles) {
            let _ = self.tx.send(wanted);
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
        /// Not playable as it is; tried again when the file changes.
        Failed(FileState),
    }

    fn run(shared: &Shared, rx: &mpsc::Receiver<WantedFiles>) {
        let init = gst::init().map_err(|e| format!("GStreamer is not available: {e}"));
        if let Err(e) = &init {
            log::error!("{e}");
        }
        let mut wanted = WantedFiles::new();
        let mut slots: BTreeMap<PathBuf, Slot> = BTreeMap::new();
        let mut last_check: Option<Instant> = None;
        loop {
            let mut changed = false;
            match rx.recv_timeout(TICK) {
                Ok(w) => {
                    wanted = w;
                    changed = true;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            while let Ok(w) = rx.try_recv() {
                wanted = w;
                changed = true;
            }
            if changed {
                slots.retain(|key, _| wanted.contains_key(key));
                shared.lock().errors.retain(|key, _| match key {
                    InputKey::Video(path) => wanted.contains_key(path),
                    _ => true,
                });
            }

            if changed || last_check.is_none_or(|t| t.elapsed() >= POLL) {
                last_check = Some(Instant::now());
                for (key, candidates) in &wanted {
                    if let Err(e) = &init {
                        shared.set_error(&InputKey::Video(key.clone()), Some(e.clone()));
                        continue;
                    }
                    start_if_needed(shared, key, candidates, &mut slots);
                }
            }

            for (key, slot) in &mut slots {
                if let Slot::Playing(player) = slot
                    && let Err(e) = player.handle_messages()
                {
                    log::warn!("video {} stopped: {e}", player.path.display());
                    shared.set_error(&InputKey::Video(key.clone()), Some(e));
                    *slot = Slot::Failed(FileState::of(&player.path));
                }
            }
        }
    }

    fn start_if_needed(
        shared: &Shared,
        key: &Path,
        candidates: &[PathBuf],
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
            Some(Slot::Failed(f)) if *f == FileState::of(path) => return,
            _ => {}
        }
        match Player::start(shared.clone(), input.clone(), path) {
            Ok(player) => {
                log::info!("playing video {}", path.display());
                shared.set_error(&input, None);
                slots.insert(key.to_owned(), Slot::Playing(player));
            }
            Err(e) => {
                log::warn!("could not play video {}: {e}", path.display());
                shared.set_error(&input, Some(e));
                slots.insert(key.to_owned(), Slot::Failed(FileState::of(path)));
            }
        }
    }

    struct Player {
        path: PathBuf,
        playbin: gst::Element,
        bus: gst::Bus,
        /// The first segment seek has been made; later loops re-seek.
        looping: bool,
    }

    impl Player {
        fn start(shared: Shared, key: InputKey, path: &Path) -> Result<Self, String> {
            let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
            let uri = gst::glib::filename_to_uri(&absolute, None).map_err(|e| e.to_string())?;
            let playbin = make("playbin")?;
            playbin.set_property("uri", uri.as_str());
            // Video only: no audio device is opened.
            playbin.set_property_from_str("flags", "video");

            let convert = make("videoconvert")?;
            if convert.has_property("n-threads") {
                convert.set_property("n-threads", 0u32); // one per core
            }
            let caps = gst_video::VideoCapsBuilder::new()
                .format_list([
                    gst_video::VideoFormat::Rgba,
                    gst_video::VideoFormat::Bgra,
                    gst_video::VideoFormat::Rgbx,
                    gst_video::VideoFormat::Bgrx,
                ])
                .build();
            let sink = gst_app::AppSink::builder()
                .caps(&caps)
                .max_buffers(1)
                .drop(true)
                .sync(true)
                .build();
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |sink| {
                        let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        if log::log_enabled!(log::Level::Trace) {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default();
                            let pts = sample.buffer().and_then(|b| b.pts());
                            log::trace!("frame {key:?} at {} ms, pts {pts:?}", now.as_millis());
                        }
                        if let Some(frame) = to_frame(&sample) {
                            shared.publish_frame(key.clone(), frame);
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );

            let bin = gst::Bin::new();
            bin.add_many([&convert, sink.upcast_ref()])
                .map_err(|e| e.to_string())?;
            convert.link(&sink).map_err(|e| e.to_string())?;
            let pad = convert
                .static_pad("sink")
                .ok_or("videoconvert has no sink pad")?;
            let ghost = gst::GhostPad::with_target(&pad).map_err(|e| e.to_string())?;
            bin.add_pad(&ghost).map_err(|e| e.to_string())?;
            playbin.set_property("video-sink", &bin);

            let bus = playbin.bus().ok_or("playbin has no bus")?;
            let player = Self {
                path: path.to_owned(),
                playbin,
                bus,
                looping: false,
            };
            player.playbin.set_state(gst::State::Playing).map_err(|_| {
                player
                    .error_message()
                    .unwrap_or_else(|| "cannot play".into())
            })?;
            Ok(player)
        }

        /// The error the player posted, if any.
        fn error_message(&self) -> Option<String> {
            let msg = self.bus.pop_filtered(&[gst::MessageType::Error])?;
            match msg.view() {
                gst::MessageView::Error(e) => Some(e.error().to_string()),
                _ => None,
            }
        }

        /// Handles loop points and errors. An error stops the player.
        fn handle_messages(&mut self) -> Result<(), String> {
            while let Some(msg) = self.bus.pop() {
                match msg.view() {
                    gst::MessageView::AsyncDone(_) if !self.looping => {
                        // Prerolled: switch to segment playback so the end
                        // of the file is announced instead of ending it.
                        self.looping = true;
                        self.seek_to_start(gst::SeekFlags::FLUSH);
                    }
                    gst::MessageView::SegmentDone(_) => {
                        self.seek_to_start(gst::SeekFlags::empty());
                    }
                    // Files that can't do segment seeks end instead: restart.
                    gst::MessageView::Eos(_) => self.seek_to_start(gst::SeekFlags::FLUSH),
                    gst::MessageView::Error(e) => {
                        let mut text = e.error().to_string();
                        if let Some(debug) = e.debug() {
                            log::debug!("{text}: {debug}");
                        }
                        if text.is_empty() {
                            text = "playback failed".into();
                        }
                        return Err(text);
                    }
                    _ => {}
                }
            }
            Ok(())
        }

        fn seek_to_start(&self, extra: gst::SeekFlags) {
            let flags = gst::SeekFlags::SEGMENT | extra;
            let result = self.playbin.seek(
                1.0,
                flags,
                gst::SeekType::Set,
                gst::ClockTime::ZERO,
                gst::SeekType::None,
                gst::ClockTime::NONE,
            );
            if result.is_err() {
                log::warn!("could not loop {}", self.path.display());
            }
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            let _ = self.playbin.set_state(gst::State::Null);
        }
    }

    fn make(factory: &str) -> Result<gst::Element, String> {
        gst::ElementFactory::make(factory)
            .build()
            .map_err(|_| format!("GStreamer element {factory} is missing (install its plugins)"))
    }

    fn to_frame(sample: &gst::Sample) -> Option<VideoFrame> {
        let buffer = sample.buffer()?;
        let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
        let format = match info.format() {
            gst_video::VideoFormat::Rgba => PixelFormat::Rgba,
            gst_video::VideoFormat::Bgra => PixelFormat::Bgra,
            gst_video::VideoFormat::Rgbx => PixelFormat::Rgbx,
            gst_video::VideoFormat::Bgrx => PixelFormat::Bgrx,
            _ => return None,
        };
        let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info).ok()?;
        let (width, height) = (info.width(), info.height());
        let stride = usize::try_from(*frame.plane_stride().first()?).ok()?;
        let data = pack_rows(
            frame.plane_data(0).ok()?,
            width as usize * 4,
            stride,
            height as usize,
        )?;
        Some(VideoFrame {
            width,
            height,
            format,
            data,
        })
    }
}
