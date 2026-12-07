//! PipeWire video input.
//!
//! One thread runs a PipeWire main loop. It watches the registry for
//! `Video/Source` nodes and keeps one input stream open for each source that
//! is both wanted and present. If the daemon is not running (Blotter
//! started first at boot) or restarts, it connects again within seconds,
//! and streams reopen as their sources reappear.
//!
//! **Safety rule:** a stream is only ever connected to a named target that is
//! on the graph, with fallback disabled. A stream with no target, or with a
//! target that has disappeared, would let the session manager link it to the
//! default video source, which is usually a camera.

use crate::pack_rows;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::thread::JoinHandle;
use std::time::Duration;

use pipewire as pw;
use pw::spa;
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::Pod;
use pw::stream::{StreamFlags, StreamListener, StreamRc, StreamState};
use pw::types::ObjectType;

use crate::{PixelFormat, Shared, SourceInfo, VideoFrame};

enum Msg {
    SetWanted(BTreeSet<String>),
    Quit,
}

pub(crate) struct Backend {
    tx: pw::channel::Sender<Msg>,
    thread: Option<JoinHandle<()>>,
}

impl Backend {
    pub(crate) fn start(shared: Shared) -> Result<Self, String> {
        let (tx, rx) = pw::channel::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("pipewire".into())
            .spawn(move || {
                if let Err(e) = run(shared, rx, &ready_tx) {
                    let _ = ready_tx.send(Err(e.to_string()));
                }
            })
            .map_err(|e| e.to_string())?;
        // Report connection failures (no PipeWire daemon) to the caller.
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx,
                thread: Some(thread),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("PipeWire thread exited during startup".into()),
        }
    }

    pub(crate) fn set_wanted(&self, names: BTreeSet<String>) {
        let _ = self.tx.send(Msg::SetWanted(names));
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Streams and the sources they may connect to. Lives on the PipeWire thread.
struct Graph {
    core: pw::core::CoreRc,
    shared: Shared,
    /// Registry id → source, for every `Video/Source` node on the graph.
    sources: HashMap<u32, SourceInfo>,
    wanted: BTreeSet<String>,
    streams: HashMap<String, (StreamRc, StreamListener<StreamData>)>,
}

impl Graph {
    /// Opens streams for wanted sources that are present; closes the rest.
    fn reconcile(&mut self) {
        let present: BTreeSet<&String> = self.sources.values().map(|s| &s.name).collect();
        let keep: BTreeSet<String> = self
            .wanted
            .iter()
            .filter(|n| present.contains(n))
            .cloned()
            .collect();

        self.streams.retain(|name, (stream, _)| {
            let k = keep.contains(name);
            if !k {
                log::info!("PipeWire: closing stream from {name}");
                let _ = stream.disconnect();
            }
            k
        });
        for name in keep {
            if self.streams.contains_key(&name) {
                continue;
            }
            match open_stream(&self.core, &self.shared, &name) {
                Ok(s) => {
                    log::info!("PipeWire: streaming from {name}");
                    self.streams.insert(name, s);
                }
                Err(e) => log::error!("PipeWire: could not stream from {name}: {e}"),
            }
        }
    }

    fn publish_sources(&self) {
        self.shared
            .set_pipewire_sources(self.sources.values().cloned().collect());
    }
}

/// How often to try to reach PipeWire while it is not running.
const RECONNECT: Duration = Duration::from_secs(2);

/// A connection to the PipeWire daemon and what is known through it.
struct Session {
    graph: Rc<RefCell<Graph>>,
    _core_listener: pw::core::Listener,
    _registry_listener: pw::registry::Listener,
    _registry: pw::registry::RegistryRc,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Close streams before the core goes away.
        self.graph.borrow_mut().streams.clear();
    }
}

impl Session {
    /// Connects to the daemon and starts following its video sources.
    /// `disconnected` is set when the daemon goes away.
    fn connect(
        context: &pw::context::ContextRc,
        shared: &Shared,
        wanted: BTreeSet<String>,
        disconnected: &Rc<Cell<bool>>,
    ) -> Result<Self, pw::Error> {
        let core = context.connect_rc(None)?;
        let registry = core.get_registry_rc()?;
        let graph = Rc::new(RefCell::new(Graph {
            core: core.clone(),
            shared: shared.clone(),
            sources: HashMap::new(),
            wanted,
            streams: HashMap::new(),
        }));

        let core_listener = core
            .add_listener_local()
            .error({
                let disconnected = disconnected.clone();
                move |id, _seq, res, message| {
                    if id == pw::core::PW_ID_CORE && res == -EPIPE {
                        log::warn!("PipeWire: lost the connection ({message})");
                        disconnected.set(true);
                    } else {
                        log::debug!("PipeWire: error on {id}: {message} ({res})");
                    }
                }
            })
            .register();

        let registry_listener = registry
            .add_listener_local()
            .global({
                let graph = graph.clone();
                move |obj| {
                    if obj.type_ != ObjectType::Node {
                        return;
                    }
                    let Some(props) = obj.props else { return };
                    if props.get("media.class") != Some("Video/Source") {
                        return;
                    }
                    let Some(name) = props.get("node.name") else {
                        return;
                    };
                    let description = props
                        .get("node.description")
                        .or_else(|| props.get("node.nick"))
                        .unwrap_or(name);
                    let source = SourceInfo {
                        name: name.to_owned(),
                        description: description.to_owned(),
                    };
                    log::debug!("PipeWire: video source appeared: {source:?}");
                    let mut g = graph.borrow_mut();
                    g.sources.insert(obj.id, source);
                    g.publish_sources();
                    g.reconcile();
                }
            })
            .global_remove({
                let graph = graph.clone();
                move |id| {
                    let mut g = graph.borrow_mut();
                    if g.sources.remove(&id).is_some() {
                        g.publish_sources();
                        g.reconcile();
                    }
                }
            })
            .register();

        Ok(Self {
            graph,
            _core_listener: core_listener,
            _registry_listener: registry_listener,
            _registry: registry,
        })
    }
}

/// `EPIPE` (Linux), which PipeWire reports when the daemon goes away.
const EPIPE: i32 = 32;

/// Runs the PipeWire thread: keeps a connection to the daemon, connecting
/// again whenever it is not running (not started yet at boot, or
/// restarted).
fn run(
    shared: Shared,
    rx: pw::channel::Receiver<Msg>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let _ = ready.send(Ok(()));

    let wanted: Rc<RefCell<BTreeSet<String>>> = Rc::default();
    let session: Rc<RefCell<Option<Session>>> = Rc::default();
    let disconnected = Rc::new(Cell::new(false));

    let _rx = rx.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        let wanted = wanted.clone();
        let session = session.clone();
        move |msg| match msg {
            Msg::SetWanted(names) => {
                wanted.replace(names.clone());
                if let Some(s) = session.borrow().as_ref() {
                    let mut g = s.graph.borrow_mut();
                    g.wanted = names;
                    g.reconcile();
                }
            }
            Msg::Quit => mainloop.quit(),
        }
    });

    let warned = Cell::new(false);
    let timer = mainloop.loop_().add_timer({
        let session = session.clone();
        let disconnected = disconnected.clone();
        let shared = shared.clone();
        move |_| {
            if disconnected.replace(false) {
                session.replace(None);
                shared.set_pipewire_running(false);
                shared.set_pipewire_sources(Vec::new());
            }
            if session.borrow().is_some() {
                return;
            }
            match Session::connect(&context, &shared, wanted.borrow().clone(), &disconnected) {
                Ok(s) => {
                    log::info!("PipeWire: connected");
                    warned.set(false);
                    session.replace(Some(s));
                    shared.set_pipewire_running(true);
                }
                Err(e) if !warned.replace(true) => {
                    log::warn!("PipeWire is not running ({e}); trying again every {RECONNECT:?}");
                }
                Err(_) => {}
            }
        }
    });
    // Connect at once, then check every couple of seconds.
    let _ = timer.update_timer(Some(Duration::from_millis(1)), Some(RECONNECT));

    mainloop.run();

    session.replace(None);
    Ok(())
}

/// Per-stream state owned by the stream's listener.
struct StreamData {
    source: String,
    shared: Shared,
    format: Option<(PixelFormat, u32, u32)>,
}

fn open_stream(
    core: &pw::core::CoreRc,
    shared: &Shared,
    target: &str,
) -> Result<(StreamRc, StreamListener<StreamData>), pw::Error> {
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        "target.object" => target,
        // Never fall back to another source (such as a camera) if the target goes away.
        "node.dont-fallback" => "true",
        *pw::keys::NODE_DONT_RECONNECT => "true",
    };
    let stream = StreamRc::new(core.clone(), "blotter-input", props)?;

    let data = StreamData {
        source: target.to_owned(),
        shared: shared.clone(),
        format: None,
    };
    let listener = stream
        .add_local_listener_with_user_data(data)
        .state_changed(|_, d, old, new| {
            log::debug!("PipeWire: {} stream {old:?} -> {new:?}", d.source);
            let key = crate::InputKey::PipeWire(d.source.clone());
            match new {
                StreamState::Error(e) => {
                    log::error!("PipeWire: {} stream error: {e}", d.source);
                    d.shared.set_error(&key, Some(format!("stream error: {e}")));
                }
                StreamState::Streaming => d.shared.set_error(&key, None),
                _ => {}
            }
        })
        .param_changed(|_, d, id, param| {
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Some(param) = param else {
                d.format = None;
                return;
            };
            let mut info = VideoInfoRaw::default();
            if info.parse(param).is_err() {
                return;
            }
            let format = match info.format() {
                VideoFormat::RGBA => PixelFormat::Rgba,
                VideoFormat::BGRA => PixelFormat::Bgra,
                VideoFormat::RGBx => PixelFormat::Rgbx,
                VideoFormat::BGRx => PixelFormat::Bgrx,
                other => {
                    log::error!(
                        "PipeWire: {} negotiated unsupported format {other:?}",
                        d.source
                    );
                    d.format = None;
                    return;
                }
            };
            let size = info.size();
            log::info!(
                "PipeWire: {} format {format:?} {}x{}",
                d.source,
                size.width,
                size.height
            );
            d.format = Some((format, size.width, size.height));
        })
        .process(|stream, d| {
            // Drain the queue and keep only the newest frame.
            let mut newest = None;
            while let Some(buffer) = stream.dequeue_buffer() {
                newest = Some(buffer);
            }
            let (Some(mut buffer), Some((format, width, height))) = (newest, d.format) else {
                return;
            };
            let Some(plane) = buffer.datas_mut().first_mut() else {
                return;
            };
            let chunk = plane.chunk();
            let (offset, size) = (chunk.offset() as usize, chunk.size() as usize);
            let stride = match chunk.stride() {
                s if s > 0 => s as usize,
                _ => width as usize * 4,
            };
            let Some(bytes) = plane.data() else { return };
            let Some(bytes) = bytes.get(offset..offset + size) else {
                return;
            };
            if let Some(data) = pack_rows(bytes, width as usize * 4, stride, height as usize) {
                d.shared.publish_frame(
                    crate::InputKey::PipeWire(d.source.clone()),
                    VideoFrame {
                        width,
                        height,
                        format,
                        data,
                    },
                );
            }
        })
        .register()?;

    let format_pod = enum_format_pod();
    let mut params = [Pod::from_bytes(&format_pod).expect("format pod is valid")];
    stream.connect(
        spa::utils::Direction::Input,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    Ok((stream, listener))
}

/// The formats we accept: 8-bit RGB(A) in either byte order, any size and rate.
fn enum_format_pod() -> Vec<u8> {
    use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    use spa::pod::{Value, property};
    use spa::utils::{Fraction, Rectangle, SpaTypes};

    let obj = spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        property!(FormatProperties::MediaType, Id, MediaType::Video),
        property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: 1920,
                height: 1080
            },
            Rectangle {
                width: 1,
                height: 1
            },
            Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 60, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction {
                num: 1000,
                denom: 1
            }
        ),
    );
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &Value::Object(obj),
    )
    .expect("format pod serializes")
    .0
    .into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_rows_strips_padding() {
        // 2x2 pixels (8 bytes per row) with 4 bytes of padding per row.
        let src: Vec<u8> = (0..24).collect();
        let packed = pack_rows(&src, 8, 12, 2).unwrap();
        assert_eq!(
            packed,
            [0, 1, 2, 3, 4, 5, 6, 7, 12, 13, 14, 15, 16, 17, 18, 19]
        );
    }

    #[test]
    fn pack_rows_accepts_unpadded_last_row() {
        let src = [0u8; 12 + 8];
        assert!(pack_rows(&src, 8, 12, 2).is_some());
        assert!(pack_rows(&src[..19], 8, 12, 2).is_none());
    }

    #[test]
    fn format_pod_parses() {
        let bytes = enum_format_pod();
        assert!(Pod::from_bytes(&bytes).is_some());
    }
}
