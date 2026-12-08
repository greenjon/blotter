//! Cameras and capture cards on Windows and macOS, through GStreamer's
//! device monitor: Media Foundation on Windows, AVFoundation on macOS.
//! Virtual cameras (OBS and the like) show up too.
//!
//! On Linux, cameras come through PipeWire instead, and this backend lists
//! nothing: it never looks at the machine's cameras there.
//!
//! One thread lists the cameras every couple of seconds, keeps a pipeline
//! running for each camera the project shows, and hands its frames over as
//! RGBA. A camera that is unplugged or fails is opened again when it is
//! back, and a failed one is also retried every so often.
//!
//! With `BLOTTER_TEST_CAMERA` set, a synthetic camera called "test" (moving
//! colour bars) is offered on every platform, for tests that must not open
//! a real camera.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use crate::video::imp::{make, rgba_caps, to_frame};
use crate::{InputKey, Shared, SourceInfo};

/// How often the camera list is read, and failed cameras looked at again.
const POLL: Duration = Duration::from_secs(2);
/// How often a camera that failed while connected is tried again.
const RETRY: Duration = Duration::from_secs(10);
/// How often pipeline messages (errors) are handled.
const TICK: Duration = Duration::from_millis(50);
/// The id of the synthetic camera.
const TEST_ID: &str = "test";

/// Whether this platform's cameras are listed through GStreamer.
const LIST_DEVICES: bool = cfg!(any(target_os = "windows", target_os = "macos"));

enum Message {
    Wanted(BTreeSet<String>),
}

pub(crate) struct Cameras {
    tx: Option<mpsc::Sender<Message>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Cameras {
    pub(crate) fn start(shared: Shared) -> Self {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("blotter-cameras".into())
            .spawn(move || run(&shared, &rx));
        let thread = spawned
            .inspect_err(|e| log::error!("could not start the camera thread: {e}"))
            .ok();
        Self {
            tx: Some(tx),
            thread,
        }
    }

    /// Which cameras to stream, by id.
    pub(crate) fn set_wanted(&self, ids: BTreeSet<String>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Message::Wanted(ids));
        }
    }
}

impl Drop for Cameras {
    /// Stops every camera before returning: GStreamer threads still running
    /// while the process exits can crash it.
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A camera that can be opened.
enum Camera {
    Device(gst::Device),
    Test,
}

impl Camera {
    fn element(&self) -> Result<gst::Element, String> {
        match self {
            Self::Device(d) => d
                .create_element(None)
                .map_err(|_| "GStreamer cannot open this camera".to_owned()),
            Self::Test => {
                let src = make("videotestsrc")?;
                src.set_property("is-live", true);
                src.set_property_from_str("pattern", "smpte");
                Ok(src)
            }
        }
    }
}

enum Slot {
    Running(Stream),
    /// Failed while connected; tried again after [`RETRY`], or when it is
    /// unplugged and comes back.
    Failed(Instant),
}

fn run(shared: &Shared, rx: &mpsc::Receiver<Message>) {
    if let Err(e) = gst::init() {
        log::error!("GStreamer is not available, so no cameras: {e}");
        return;
    }
    let test_camera = std::env::var_os("BLOTTER_TEST_CAMERA").is_some();
    let monitor = LIST_DEVICES.then(|| {
        let monitor = gst::DeviceMonitor::new();
        monitor.add_filter(Some("Video/Source"), None);
        monitor
    });
    let mut wanted = BTreeSet::new();
    let mut slots: BTreeMap<String, Slot> = BTreeMap::new();
    let mut last_check: Option<Instant> = None;
    loop {
        let mut changed = false;
        let mut handle = |msg| match msg {
            Message::Wanted(ids) => {
                wanted = ids;
                changed = true;
            }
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
            slots.retain(|id, _| wanted.contains(id));
            shared.lock().errors.retain(|key, _| match key {
                InputKey::Camera(id) => wanted.contains(id),
                _ => true,
            });
        }

        if changed || last_check.is_none_or(|t| t.elapsed() >= POLL) {
            last_check = Some(Instant::now());
            let cameras = list(monitor.as_ref(), test_camera);
            shared.set_camera_sources(cameras.values().map(|(info, _)| info.clone()).collect());
            for id in &wanted {
                let key = InputKey::Camera(id.clone());
                let Some((info, camera)) = cameras.get(id) else {
                    // Unplugged: forget any failure, so it opens as soon as
                    // it is back.
                    slots.remove(id);
                    shared.set_error(&key, Some("not connected".into()));
                    continue;
                };
                match slots.get(id) {
                    Some(Slot::Running(_)) => continue,
                    Some(Slot::Failed(at)) if at.elapsed() < RETRY => continue,
                    _ => {}
                }
                match Stream::start(shared.clone(), key.clone(), camera) {
                    Ok(stream) => {
                        // Any error stays until the first frame clears it.
                        log::info!("opened camera {}", info.description);
                        slots.insert(id.clone(), Slot::Running(stream));
                    }
                    Err(e) => {
                        log::warn!("could not open camera {}: {e}", info.description);
                        shared.set_error(&key, Some(e));
                        slots.insert(id.clone(), Slot::Failed(Instant::now()));
                    }
                }
            }
        }

        for (id, slot) in &mut slots {
            if let Slot::Running(stream) = slot
                && let Err(e) = stream.check()
            {
                log::warn!("camera {id} stopped: {e}");
                shared.set_error(&InputKey::Camera(id.clone()), Some(e));
                *slot = Slot::Failed(Instant::now());
            }
        }
    }
}

/// The cameras there are now, by id.
fn list(
    monitor: Option<&gst::DeviceMonitor>,
    test_camera: bool,
) -> BTreeMap<String, (SourceInfo, Camera)> {
    let mut cameras = BTreeMap::new();
    if let Some(monitor) = monitor {
        for device in monitor.devices() {
            let description = device.display_name().to_string();
            let name = device_id(&device).unwrap_or_else(|| description.clone());
            let info = SourceInfo {
                name: name.clone(),
                description,
            };
            cameras
                .entry(name)
                .or_insert((info, Camera::Device(device)));
        }
    }
    if test_camera {
        let info = SourceInfo {
            name: TEST_ID.into(),
            description: "Test camera (colour bars)".into(),
        };
        cameras.insert(TEST_ID.into(), (info, Camera::Test));
    }
    cameras
}

/// An identifier for a camera that stays the same across replugging and
/// restarts, where the platform gives one: Media Foundation's device path,
/// or AVFoundation's unique id. Otherwise the camera's name is used.
fn device_id(device: &gst::Device) -> Option<String> {
    let props = device.properties()?;
    ["device.path", "avf.unique_id", "device.id"]
        .into_iter()
        .find_map(|key| props.get::<String>(key).ok())
        .filter(|id| !id.is_empty())
}

/// A running camera pipeline.
struct Stream {
    pipeline: gst::Pipeline,
    bus: gst::Bus,
}

impl Stream {
    fn start(shared: Shared, key: InputKey, camera: &Camera) -> Result<Self, String> {
        let src = camera.element()?;
        let convert = make("videoconvert")?;
        let sink = gst_app::AppSink::builder()
            .caps(&rgba_caps())
            .max_buffers(1)
            .drop(true)
            // Live: show each frame as it comes.
            .sync(false)
            .build();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if let Some(frame) = to_frame(&sample) {
                        shared.publish_frame(key.clone(), frame);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let pipeline = gst::Pipeline::new();
        pipeline
            .add_many([&src, &convert, sink.upcast_ref()])
            .map_err(|e| e.to_string())?;
        gst::Element::link_many([&src, &convert, sink.upcast_ref()]).map_err(|e| e.to_string())?;
        let bus = pipeline.bus().ok_or("the camera pipeline has no bus")?;
        let stream = Self { pipeline, bus };
        stream
            .pipeline
            .set_state(gst::State::Playing)
            .map_err(|_| {
                stream
                    .error()
                    .unwrap_or_else(|| "cannot start the camera".into())
            })?;
        Ok(stream)
    }

    /// The error the pipeline posted, if any.
    fn error(&self) -> Option<String> {
        let msg = self.bus.pop_filtered(&[gst::MessageType::Error])?;
        match msg.view() {
            gst::MessageView::Error(e) => Some(e.error().to_string()),
            _ => None,
        }
    }

    /// Err if the camera has stopped: an error, or the end of its stream.
    fn check(&self) -> Result<(), String> {
        while let Some(msg) = self.bus.pop() {
            match msg.view() {
                gst::MessageView::Error(e) => {
                    if let Some(debug) = e.debug() {
                        log::debug!("{}: {debug}", e.error());
                    }
                    let text = e.error().to_string();
                    return Err(if text.is_empty() {
                        "the camera failed".into()
                    } else {
                        text
                    });
                }
                gst::MessageView::Eos(_) => return Err("the camera stopped".into()),
                _ => {}
            }
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
