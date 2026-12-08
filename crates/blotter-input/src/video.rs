//! Video files, played with GStreamer (`video` feature). Android has its
//! own player, on the system's decoders: see `video_android.rs`.
//!
//! Each file gets a `playbin` with audio off, whose video ends in an appsink
//! that hands RGBA-family frames to the renderer in real time. Files loop
//! seamlessly through segment seeks: the demuxer reports the end of the
//! segment early, and the next pass is queued before the last frame plays.
//! Speed, start and end points are seek parameters, so they change on a
//! running player without restarting it.
//!
//! Every player runs on the same clock, so restarting them together keeps
//! them in step frame for frame.
//!
//! One thread manages every player. Like images, missing files are looked
//! for again every couple of seconds, and a file that failed to play is
//! tried again when it changes on disk, and every so often anyway (a
//! glitch, or a USB stick pulled out and put back).

#[cfg(not(target_os = "android"))]
use crate::{InputKey, Shared, WantedVideos};

#[cfg(all(feature = "video", not(target_os = "android")))]
pub(crate) use imp::Players;

#[cfg(target_os = "android")]
pub(crate) use crate::video_android::Players;

#[cfg(not(any(feature = "video", target_os = "android")))]
pub(crate) struct Players {
    shared: Shared,
}

#[cfg(not(any(feature = "video", target_os = "android")))]
impl Players {
    pub(crate) fn start(shared: Shared) -> Self {
        Self { shared }
    }

    pub(crate) fn set_wanted(&self, wanted: WantedVideos) {
        self.shared.lock().errors.retain(|key, _| match key {
            InputKey::Video(path) => wanted.contains_key(path),
            _ => true,
        });
        for key in wanted.into_keys() {
            let error = "this build of Blotter has no video support".to_owned();
            self.shared.set_error(&InputKey::Video(key), Some(error));
        }
    }

    pub(crate) fn restart(&self) {}
}

#[cfg(all(feature = "video", not(target_os = "android")))]
pub(crate) mod imp {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::{Duration, Instant, SystemTime};

    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app as gst_app;
    use gstreamer_video as gst_video;
    use gstreamer_video::prelude::*;

    use super::{InputKey, Shared, WantedVideos};
    use crate::{PixelFormat, PlaybackSettings, VideoFrame, pack_rows};

    /// How often missing or failed files are checked again.
    const POLL: Duration = Duration::from_secs(2);
    /// How often a file that failed to play is tried again.
    const RETRY: Duration = Duration::from_secs(10);
    /// How often player messages (loop points, errors) are handled. Loop
    /// points are reported ahead of time, so this does not cause gaps.
    const TICK: Duration = Duration::from_millis(20);
    /// How long a synced restart waits for every player to be ready.
    const PREROLL_WAIT: Duration = Duration::from_secs(3);
    /// Lead time before players restarted together start, so they all can.
    const START_LEAD: Duration = Duration::from_millis(100);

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
        /// Stops every player before returning: GStreamer threads still
        /// running while the process exits can crash it.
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
        /// Not playable as it is; tried again when the file changes, or
        /// after [`RETRY`].
        Failed(FileState, Instant),
    }

    fn run(shared: &Shared, rx: &mpsc::Receiver<Message>) {
        let init = gst::init().map_err(|e| format!("GStreamer is not available: {e}"));
        if let Err(e) = &init {
            log::error!("{e}");
        }
        // One clock for every player, so they can be started in step.
        let clock = init.is_ok().then(gst::SystemClock::obtain);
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
                        p.set_settings(*settings);
                    }
                }
            }

            if changed || last_check.is_none_or(|t| t.elapsed() >= POLL) {
                last_check = Some(Instant::now());
                for (key, (candidates, settings)) in &wanted {
                    if let Err(e) = &init {
                        shared.set_error(&InputKey::Video(key.clone()), Some(e.clone()));
                        continue;
                    }
                    start_if_needed(
                        shared,
                        key,
                        candidates,
                        *settings,
                        clock.as_ref(),
                        &mut slots,
                    );
                }
            }

            if restart && let Some(clock) = &clock {
                restart_together(&mut slots, clock);
            }

            for (key, slot) in &mut slots {
                if let Slot::Playing(player) = slot
                    && let Err(e) = player.handle_messages()
                {
                    log::warn!("video {} stopped: {e}", player.path.display());
                    shared.set_error(&InputKey::Video(key.clone()), Some(e));
                    *slot = Slot::Failed(FileState::of(&player.path), Instant::now());
                }
            }
        }
    }

    /// Restarts every player from its start point, all on the same frame:
    /// each is paused at its start, then all are set to begin playing at
    /// one moment on the shared clock.
    fn restart_together(slots: &mut BTreeMap<PathBuf, Slot>, clock: &gst::Clock) {
        let mut players: Vec<&mut Player> = slots
            .values_mut()
            .filter_map(|s| match s {
                Slot::Playing(p) => Some(p),
                Slot::Failed(..) => None,
            })
            .collect();
        if players.is_empty() {
            return;
        }
        for p in &mut players {
            let _ = p.playbin.set_state(gst::State::Paused);
            p.started = true;
            p.seek(gst::SeekFlags::FLUSH, None);
        }
        let deadline = Instant::now() + PREROLL_WAIT;
        for p in &players {
            let left = deadline.saturating_duration_since(Instant::now());
            let _ = p
                .playbin
                .state(gst::ClockTime::from_nseconds(left.as_nanos() as u64));
        }
        let now = clock.time();
        let base = now + gst::ClockTime::from_nseconds(START_LEAD.as_nanos() as u64);
        for p in players {
            // With no start time, going to Playing keeps the base time.
            p.playbin.set_start_time(gst::ClockTime::NONE);
            p.playbin.set_base_time(base);
            let _ = p.playbin.set_state(gst::State::Playing);
        }
        log::info!("videos restarted together");
    }

    fn start_if_needed(
        shared: &Shared,
        key: &Path,
        candidates: &[PathBuf],
        settings: PlaybackSettings,
        clock: Option<&gst::Clock>,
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
            Some(Slot::Failed(f, at)) if *f == FileState::of(path) && at.elapsed() < RETRY => {
                return;
            }
            _ => {}
        }
        match Player::start(shared.clone(), input.clone(), path, settings, clock) {
            Ok(player) => {
                // Any error stays until the first frame clears it, so a
                // retry that fails again does not flicker.
                log::info!("playing video {}", path.display());
                slots.insert(key.to_owned(), Slot::Playing(player));
            }
            Err(e) => {
                log::warn!("could not play video {}: {e}", path.display());
                shared.set_error(&input, Some(e));
                slots.insert(
                    key.to_owned(),
                    Slot::Failed(FileState::of(path), Instant::now()),
                );
            }
        }
    }

    struct Player {
        path: PathBuf,
        playbin: gst::Element,
        bus: gst::Bus,
        settings: PlaybackSettings,
        /// The first seek has been made (after prerolling); from then on
        /// loops and setting changes seek directly.
        started: bool,
    }

    impl Player {
        fn start(
            shared: Shared,
            key: InputKey,
            path: &Path,
            settings: PlaybackSettings,
            clock: Option<&gst::Clock>,
        ) -> Result<Self, String> {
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
            let sink = gst_app::AppSink::builder()
                .caps(&rgba_caps())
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
            if let (Some(clock), Some(pipeline)) = (clock, playbin.downcast_ref::<gst::Pipeline>())
            {
                pipeline.use_clock(Some(clock));
            }

            let bus = playbin.bus().ok_or("playbin has no bus")?;
            let player = Self {
                path: path.to_owned(),
                playbin,
                bus,
                settings,
                started: false,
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

        /// Applies new settings. A speed change carries on from where the
        /// video is; new start or end points or loop mode go to the start.
        fn set_settings(&mut self, settings: PlaybackSettings) {
            if settings == self.settings {
                return;
            }
            let only_speed = PlaybackSettings {
                speed: settings.speed,
                ..self.settings
            } == settings;
            self.settings = settings;
            if !self.started {
                return; // The first seek uses them.
            }
            let from = if only_speed {
                self.playbin.query_position::<gst::ClockTime>()
            } else {
                None
            };
            self.seek(gst::SeekFlags::FLUSH, from);
        }

        /// Handles loop points and errors. An error stops the player.
        fn handle_messages(&mut self) -> Result<(), String> {
            while let Some(msg) = self.bus.pop() {
                match msg.view() {
                    gst::MessageView::AsyncDone(_) if !self.started => {
                        // Prerolled: seek to the start point, in segment
                        // mode so the end is announced instead of ending.
                        self.started = true;
                        self.seek(gst::SeekFlags::FLUSH, None);
                    }
                    gst::MessageView::SegmentDone(_) if self.settings.looping => {
                        self.seek(gst::SeekFlags::empty(), None);
                    }
                    // Files that can't do segment seeks end instead:
                    // restart them. Playing once holds the last frame.
                    gst::MessageView::Eos(_) if self.settings.looping => {
                        self.seek(gst::SeekFlags::FLUSH, None);
                    }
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

        /// Seeks to the start point, or to `from` (clamped to the start and
        /// end points), with the current speed and end point.
        fn seek(&self, extra: gst::SeekFlags, from: Option<gst::ClockTime>) {
            let s = self.settings;
            let seconds = |t: f64| gst::ClockTime::from_nseconds((t.max(0.0) * 1e9) as u64);
            let start = seconds(s.start);
            let mut position = from.map_or(start, |p| p.max(start));
            let (stop_type, stop) = match s.end {
                Some(end) => {
                    let end = seconds(end);
                    position = position.min(end);
                    (gst::SeekType::Set, Some(end))
                }
                None => (gst::SeekType::None, gst::ClockTime::NONE),
            };
            let mut flags = extra;
            if s.looping {
                flags |= gst::SeekFlags::SEGMENT;
            }
            if s.start > 0.0 || from.is_some() {
                // Land on the exact frame, not the keyframe before it.
                flags |= gst::SeekFlags::ACCURATE;
            }
            let result = self.playbin.seek(
                s.speed.clamp(0.1, 4.0),
                flags,
                gst::SeekType::Set,
                position,
                stop_type,
                stop,
            );
            if result.is_err() {
                log::warn!("could not seek in {}", self.path.display());
            }
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            let _ = self.playbin.set_state(gst::State::Null);
        }
    }

    /// The frame formats Blotter takes: the RGBA family, 4 bytes a pixel.
    pub(crate) fn rgba_caps() -> gst::Caps {
        gst_video::VideoCapsBuilder::new()
            .format_list([
                gst_video::VideoFormat::Rgba,
                gst_video::VideoFormat::Bgra,
                gst_video::VideoFormat::Rgbx,
                gst_video::VideoFormat::Bgrx,
            ])
            .build()
    }

    pub(crate) fn make(factory: &str) -> Result<gst::Element, String> {
        gst::ElementFactory::make(factory)
            .build()
            .map_err(|_| format!("GStreamer element {factory} is missing (install its plugins)"))
    }

    pub(crate) fn to_frame(sample: &gst::Sample) -> Option<VideoFrame> {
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
