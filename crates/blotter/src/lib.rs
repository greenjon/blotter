//! Blotter's application: owns the windows, the GL context and the event
//! loop. `main.rs` starts it on the desktop; on Android the system calls
//! `android_main`.

#[cfg(target_os = "android")]
mod android;
mod args;
mod autostart;
mod control;
mod document;
mod gl_window;
mod live;
mod session;
mod supervise;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use blotter_core::{
    Command, ControlAction, History, MidiBinding, MidiInput, Project, SceneId, Source, Surface,
    SurfaceId, file, file_candidates,
};
use blotter_input::{InputKey, Inputs, PlaybackSettings, WantedFiles, WantedVideos};
use blotter_render::{FrameRef, Outline, Renderer, View, Viewport, source_key};
use blotter_ui::{Editor, EditorAction, EditorInfo, SourceChoice, SourceStatus};
use glow::HasContext;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::monitor::MonitorHandle;
use winit::window::{Fullscreen, Window, WindowId};

use crate::args::Args;
use crate::control::osc::{OscCommand, OscServer, Ref};
use crate::control::remote::RemoteServer;
use crate::control::{ControlEvent, MidiMapper, midi::Midi};
use crate::gl_window::{Gl, GlWindow};
use crate::live::Live;
use crate::session::Session;

/// How long a smoke test may wait for its first video frame.
const SMOKE_TIMEOUT: Duration = Duration::from_secs(20);
/// Android, in the background: how soon to draw the next output frame
/// (buffer swaps wait for the display, so this only caps the rate)...
#[cfg(target_os = "android")]
const BACKGROUND_FRAME: Duration = Duration::from_millis(8);
/// ...and how often to look around with no second display.
#[cfg(target_os = "android")]
const BACKGROUND_IDLE: Duration = Duration::from_secs(1);

/// The desktop entry point.
pub fn main() {
    let bundled_gstreamer = use_bundled_gstreamer();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    if let Some(plugins) = bundled_gstreamer {
        log::info!("using the GStreamer plugins in {}", plugins.display());
    }
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}\n\n{}", args::USAGE);
            std::process::exit(2);
        }
    };
    if args.help {
        println!("{}", args::USAGE);
        return;
    }
    if args.supervise {
        let rest = std::env::args()
            .skip(1)
            .filter(|a| a != "--supervise")
            .collect();
        std::process::exit(supervise::run(rest));
    }

    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .expect("could not create event loop");
    std::process::exit(run(event_loop, args));
}

/// The Android entry point, called by the activity's native glue.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    use winit::platform::android::EventLoopBuilderExtAndroid;
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("blotter"),
    );
    if let Some(dir) = app.internal_data_path() {
        session::set_data_dir(dir);
    }
    android::set_app(app.clone());
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .with_android_app(app)
        .build()
        .expect("could not create event loop");
    // Android has OpenGL ES only.
    let args = Args {
        force_gles: true,
        ..Args::default()
    };
    run(event_loop, args);
}

/// Runs the application until it quits; returns the exit code.
fn run(event_loop: EventLoop<UserEvent>, args: Args) -> i32 {
    let proxy = event_loop.create_proxy();
    #[cfg(target_os = "android")]
    {
        let proxy = std::sync::Mutex::new(proxy.clone());
        android::set_waker(move || {
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(UserEvent::Android);
            }
        });
    }
    let mut app = App {
        args,
        proxy,
        running: None,
        exit_code: 0,
        started: Instant::now(),
    };
    if let Err(e) = event_loop.run_app(&mut app) {
        log::error!("event loop error: {e}");
        return 1;
    }
    app.exit_code
}

/// Whether a source is delivering pictures. `present` says whether a
/// PipeWire node is on the graph.
fn source_status(
    inputs: &Inputs,
    renderer: &Renderer,
    source: &Source,
    present: &dyn Fn(&str) -> bool,
) -> SourceStatus {
    let Some(key) = source_key(source) else {
        return SourceStatus::Live;
    };
    let input = match source {
        Source::PipeWire { node } => {
            if !inputs.pipewire_running() {
                let why = if cfg!(target_os = "linux") {
                    "PipeWire is not running"
                } else {
                    "PipeWire is only on Linux"
                };
                return SourceStatus::Lost(why.into());
            }
            if !present(node) {
                return SourceStatus::Lost(format!("{node} is not running"));
            }
            InputKey::PipeWire(node.clone())
        }
        Source::Camera { id } => InputKey::Camera(id.clone()),
        Source::Image { path } => InputKey::Image(path.clone()),
        Source::Video { path, .. } => InputKey::Video(path.clone()),
        _ => return SourceStatus::Live,
    };
    if let Some(why) = inputs.error(&input) {
        SourceStatus::Lost(why)
    } else if renderer.has_source(&key) {
        SourceStatus::Live
    } else {
        SourceStatus::Starting
    }
}

/// The desktop's name for Blotter: its Wayland app id and X11 class, which
/// match the installed `.desktop` file so the windows get its icon.
const APP_ID: &str = "io.github.greenjon.blotter";

fn app_window(title: &str) -> winit::window::WindowAttributes {
    let attributes = Window::default_attributes().with_title(title);
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
    let attributes = {
        // Sets the X11 class too: winit keeps one name for both.
        use winit::platform::wayland::WindowAttributesExtWayland;
        attributes.with_name(APP_ID, "blotter")
    };
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "android")))))]
    let _ = APP_ID;
    attributes
}

/// Points GStreamer at the plugins shipped with the executable, if there
/// are any (the Windows package and the macOS app bundle them), so no
/// installed GStreamer is needed and none is mixed in. Returns the plugin
/// folder.
///
/// Must run before any other thread starts, since it changes the
/// environment.
fn use_bundled_gstreamer() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_owned();
    // Next to the executable (Windows), or in the app's PlugIns folder
    // (macOS: Blotter.app/Contents/MacOS/blotter).
    let plugins = [dir.join("gstreamer-1.0"), dir.join("../PlugIns")]
        .into_iter()
        .find(|p| p.is_dir())?;
    let scanner = dir.join(format!(
        "gst-plugin-scanner{}",
        std::env::consts::EXE_SUFFIX
    ));
    // SAFETY: called first thing in `main`, while there is only one thread.
    unsafe {
        std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", &plugins);
        std::env::remove_var("GST_PLUGIN_PATH_1_0");
        std::env::remove_var("GST_PLUGIN_PATH");
        if scanner.is_file() {
            std::env::set_var("GST_PLUGIN_SCANNER_1_0", &scanner);
        }
        // A registry of our own, so an installed GStreamer of the same
        // version doesn't make each side rescan its plugins every start.
        if let Some(cache) = dirs::cache_dir() {
            let registry = cache.join("blotter").join("gstreamer-registry.bin");
            std::env::set_var("GST_REGISTRY_1_0", registry);
        }
    }
    Some(plugins)
}

/// Events sent to the event loop from other threads.
enum UserEvent {
    /// egui or an input backend wants a repaint after this delay.
    Wake(Duration),
    /// A file dialog closed, with the chosen path if any.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    DialogClosed(Dialog, Option<PathBuf>),
    /// From a MIDI controller or OSC.
    Control(ControlEvent),
    /// Android's second display came or went, or its file picker closed.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Android,
}

#[derive(Clone, Copy, Debug)]
enum Dialog {
    Open,
    SaveAs,
    /// Choose a media file for this surface.
    Media(SurfaceId, blotter_ui::MediaKind, blotter_ui::SourceSlot),
}

struct App {
    args: Args,
    proxy: EventLoopProxy<UserEvent>,
    running: Option<Running>,
    exit_code: i32,
    started: Instant,
}

struct Output {
    window: GlWindow,
    monitor: usize,
}

/// Everything that exists while the editor window is open.
///
/// Field order is drop order: windows go before the GL context.
struct Running {
    /// Android: the projector output on a second display.
    #[cfg(target_os = "android")]
    display_output: Option<gl_window::GlWindow<android::OutputWindow>>,
    /// Android: the change of the second display last acted on.
    #[cfg(target_os = "android")]
    display_generation: u64,
    /// Android has taken the editor's window away (Blotter is in the
    /// background, or the file picker is up). The output keeps going.
    #[cfg(target_os = "android")]
    background: bool,
    /// Android: the camera permission has been asked for this run.
    #[cfg(target_os = "android")]
    asked_camera: bool,
    output: Option<Output>,
    editor_window: GlWindow,
    egui: egui_glow::EguiGlow,
    renderer: Renderer,
    glow: Arc<glow::Context>,
    gl: Gl,
    inputs: Inputs,
    editor: Editor,
    project: Project,
    history: History,
    status: String,
    monitors: Vec<MonitorHandle>,
    /// PipeWire node names the inputs were last asked to stream.
    wanted: BTreeSet<String>,
    wanted_images: WantedFiles,
    wanted_videos: WantedVideos,
    /// Cameras the inputs were last asked to stream, and whether Blotter
    /// could use cameras then.
    wanted_cameras: (BTreeSet<String>, bool),
    /// Live sources (by `source_key`) that are lost.
    lost: BTreeSet<String>,
    /// Starts at login (`None`: unsupported). Checked once, not per frame.
    autostart: Option<bool>,
    frames_drawn: u64,
    video_frames: u64,
    next_repaint: Option<Instant>,

    // Document state; see document.rs.
    proxy: EventLoopProxy<UserEvent>,
    /// `None` in smoke tests or where the platform has no data directory.
    session: Option<Session>,
    project_path: Option<PathBuf>,
    /// Bumped on every change to the project or session state.
    rev: u64,
    /// `rev` when the project was last saved to or loaded from its file.
    saved_rev: Option<u64>,
    /// `rev` when the session was last autosaved.
    autosaved_rev: Option<u64>,
    last_change: Instant,
    dialog_open: bool,
    notice: Option<String>,
    title: String,
    /// Monitor name from the resumed session, to reopen the output on.
    resume_monitor: Option<String>,
    /// The mapping can't be edited; see [`Command::changes_mapping`].
    show_mode: bool,
    /// Scene changes and the automatic cycle.
    live: Live,
    /// `None` in smoke tests.
    midi: Option<Midi>,
    midi_map: MidiMapper,
    /// The action waiting for a MIDI control to be moved.
    learning: Option<ControlAction>,
    osc: Option<OscServer>,
    /// Whether OSC is listening, or why not, for the editor.
    osc_status: Option<String>,
    /// A port OSC could not listen on, so it isn't retried every frame.
    osc_failed: Option<u16>,
    remote: Option<RemoteServer>,
    /// Whether the phone remote is serving, or why not.
    remote_status: Option<String>,
    /// A port the remote could not listen on, so it isn't retried every frame.
    remote_failed: Option<u16>,
    /// What the phone remote shows, as JSON.
    remote_state: Arc<std::sync::Mutex<String>>,
    /// Links to the remote, one per network address, and when they were
    /// last looked up (addresses change when Wi-Fi does).
    remote_urls: Vec<String>,
    remote_urls_at: Option<Instant>,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, msg: &str) {
        log::error!("{msg}");
        self.exit_code = 1;
        event_loop.exit();
    }

    fn start(&mut self, event_loop: &ActiveEventLoop) -> Result<Running, String> {
        let attributes = app_window("Blotter").with_inner_size(LogicalSize::new(1280.0, 800.0));
        let (gl, editor_window) = Gl::new(event_loop, attributes, self.args.force_gles)
            .map_err(|e| format!("could not open a GL window: {e}"))?;
        let glow = Arc::new(gl.load_glow());
        // SAFETY: the context is current (Gl::new leaves it current).
        let status = unsafe {
            format!(
                "{} · {}",
                glow.get_parameter_string(glow::VERSION),
                glow.get_parameter_string(glow::RENDERER)
            )
        };
        log::info!("GL: {status} ({:?})", gl.flavor);
        disable_srgb_writes(&glow, gl.flavor);

        let renderer =
            Renderer::new(&glow, gl.flavor).map_err(|e| format!("renderer setup failed: {e}"))?;
        let egui = egui_glow::EguiGlow::new(event_loop, glow.clone(), None, None, true);
        let proxy = self.proxy.clone();
        egui.egui_ctx.set_request_repaint_callback(move |info| {
            // Fails only once the event loop has exited, when nothing needs painting.
            let _ = proxy.send_event(UserEvent::Wake(info.delay));
        });
        let proxy = self.proxy.clone();
        let inputs = Inputs::new(move || {
            let _ = proxy.send_event(UserEvent::Wake(Duration::ZERO));
        });

        // Smoke tests must not depend on, or disturb, the user's session.
        let session = if self.args.smoke_frames.is_some() {
            None
        } else {
            Session::in_data_dir()
        };
        let resumed = match (&self.args.project, self.args.fresh, &session) {
            (None, false, Some(s)) => s.resume(),
            _ => None,
        };
        let mut show_mode = self.args.show;
        let mut active_scene = None;
        let mut master = 1.0;
        let (mut project, project_path, dirty, resume_monitor, autosaved) =
            match (&self.args.project, resumed) {
                (Some(path), _) => {
                    let p = file::load(path)
                        .map_err(|e| format!("could not open {}: {e}", path.display()))?;
                    (p, Some(path.clone()), false, None, false)
                }
                (None, Some((p, state))) => {
                    log::info!("resuming the last session");
                    show_mode |= state.show_mode;
                    active_scene = state.active_scene;
                    master = state.master.clamp(0.0, 1.0);
                    (
                        p,
                        state.project_path,
                        state.dirty,
                        state.output_monitor,
                        true,
                    )
                }
                // Counts as autosaved, so an untouched fresh start keeps the old autosave.
                (None, None) => (Project::with_default_surface(), None, false, None, true),
            };
        if show_mode {
            log::info!("show mode");
        }
        if let Some(wanted) = &self.args.scene {
            let id = find_scene(&project, wanted)
                .ok_or_else(|| format!("no scene {wanted} in the project"))?;
            let looks = project
                .scene(id)
                .map(|s| s.looks.clone())
                .unwrap_or_default();
            project.apply_looks(&looks);
            active_scene = Some(id);
        }
        if let Some(node) = &self.args.pipewire
            && let Some(first) = project.surfaces.first_mut()
        {
            first.source = Source::PipeWire { node: node.clone() };
        }

        let monitors: Vec<_> = event_loop.available_monitors().collect();
        for (i, m) in monitors.iter().enumerate() {
            log::info!("monitor {i}: {}", monitor_label(m));
        }

        Ok(Running {
            output: None,
            #[cfg(target_os = "android")]
            display_output: None,
            #[cfg(target_os = "android")]
            display_generation: 0,
            #[cfg(target_os = "android")]
            background: false,
            #[cfg(target_os = "android")]
            asked_camera: false,
            editor_window,
            egui,
            renderer,
            glow,
            gl,
            inputs,
            editor: Editor::default(),
            project,
            history: History::default(),
            status,
            monitors,
            wanted: BTreeSet::new(),
            wanted_images: WantedFiles::new(),
            wanted_videos: WantedVideos::new(),
            wanted_cameras: (BTreeSet::new(), false),
            lost: BTreeSet::new(),
            autostart: autostart::enabled(),
            frames_drawn: 0,
            video_frames: 0,
            next_repaint: None,
            proxy: self.proxy.clone(),
            session,
            project_path,
            rev: 0,
            saved_rev: (!dirty).then_some(0),
            autosaved_rev: autosaved.then_some(0),
            last_change: Instant::now(),
            dialog_open: false,
            notice: None,
            title: String::new(),
            resume_monitor,
            show_mode,
            live: {
                let mut live = Live::new(active_scene);
                live.master = master;
                live
            },
            midi: self.args.smoke_frames.is_none().then(|| {
                let proxy = self.proxy.clone();
                Midi::start(move |event| {
                    let _ = proxy.send_event(UserEvent::Control(ControlEvent::Midi(event)));
                })
            }),
            midi_map: MidiMapper::default(),
            learning: None,
            osc: None,
            osc_status: None,
            osc_failed: None,
            remote: None,
            remote_status: None,
            remote_failed: None,
            remote_state: Arc::default(),
            remote_urls: Vec::new(),
            remote_urls_at: None,
        })
    }

    fn smoke_done(&mut self, event_loop: &ActiveEventLoop, passed: bool) {
        let (frames, video) = self
            .running
            .as_ref()
            .map_or((0, 0), |r| (r.frames_drawn, r.video_frames));
        if passed {
            log::info!("smoke test passed after {frames} frames ({video} video frames)");
        } else {
            self.exit_code = 1;
            log::error!(
                "smoke test failed: preview centre pixel is dark after {frames} frames ({video} video frames)"
            );
        }
        event_loop.exit();
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(_r) = &mut self.running {
            #[cfg(target_os = "android")]
            _r.come_back();
            return;
        }
        let mut running = match self.start(event_loop) {
            Ok(r) => r,
            Err(e) => return self.fail(event_loop, &e),
        };
        if let Some(n) = self.args.output {
            if let Err(e) = running.open_output(event_loop, n) {
                return self.fail(event_loop, &e);
            }
        } else if let Some(name) = running.resume_monitor.take() {
            // Reopen the output where it was, if that monitor is still connected.
            match running
                .monitors
                .iter()
                .position(|m| m.name().as_deref() == Some(&name))
            {
                Some(n) => {
                    if let Err(e) = running.open_output(event_loop, n) {
                        log::error!("{e}");
                    }
                }
                None => log::warn!("monitor {name} from the last session is not connected"),
            }
        }
        running.update_title();
        running.editor_window.window.request_redraw();
        self.running = Some(running);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(r) = &mut self.running else { return };

        if r.output
            .as_ref()
            .is_some_and(|o| o.window.window.id() == id)
        {
            match event {
                WindowEvent::CloseRequested => r.close_output(),
                WindowEvent::KeyboardInput {
                    event:
                        KeyEvent {
                            logical_key: Key::Named(NamedKey::Escape),
                            state: ElementState::Pressed,
                            ..
                        },
                    ..
                } => r.close_output(),
                WindowEvent::Resized(size) => {
                    if let Some(o) = &r.output {
                        r.gl.resize(&o.window, size);
                    }
                    r.editor_window.window.request_redraw();
                }
                // The editor's redraw draws the output too.
                WindowEvent::RedrawRequested => r.editor_window.window.request_redraw(),
                _ => {}
            }
            return;
        }

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                r.gl.resize(&r.editor_window, size);
                r.editor_window.window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                if let Some(passed) = r.redraw(event_loop, &self.args) {
                    self.smoke_done(event_loop, passed);
                }
            }
            // Android's Back key closes what is open, as Escape does.
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        logical_key: Key::Named(NamedKey::BrowserBack),
                        state,
                        repeat,
                        ..
                    },
                ..
            } if cfg!(target_os = "android") => {
                r.egui
                    .egui_winit
                    .egui_input_mut()
                    .events
                    .push(egui::Event::Key {
                        key: egui::Key::Escape,
                        physical_key: None,
                        pressed: state == ElementState::Pressed,
                        repeat,
                        modifiers: egui::Modifiers::NONE,
                    });
                r.editor_window.window.request_redraw();
            }
            other => {
                let response = r.egui.on_window_event(&r.editor_window.window, &other);
                if response.repaint {
                    r.editor_window.window.request_redraw();
                }
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        let Some(r) = &mut self.running else { return };
        match event {
            UserEvent::Wake(delay) => {
                if let Some(at) = Instant::now().checked_add(delay) {
                    r.next_repaint = Some(r.next_repaint.map_or(at, |t| t.min(at)));
                }
            }
            UserEvent::DialogClosed(kind, path) => {
                r.dialog_closed(kind, path);
                r.editor_window.window.request_redraw();
            }
            UserEvent::Control(event) => {
                r.handle_control(event);
                r.editor_window.window.request_redraw();
            }
            UserEvent::Android => {
                #[cfg(target_os = "android")]
                r.sync_android();
                r.editor_window.window.request_redraw();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.args.smoke_frames.is_some() && self.started.elapsed() > SMOKE_TIMEOUT {
            return self.fail(
                event_loop,
                "smoke test timed out waiting for video frames or images",
            );
        }
        let Some(r) = &mut self.running else { return };
        if self.args.smoke_frames.is_some() {
            r.editor_window.window.request_redraw();
            event_loop.set_control_flow(ControlFlow::Poll);
            return;
        }
        let now = Instant::now();
        if r.autosave_due().is_some_and(|t| t <= now) {
            r.autosave();
        }
        #[cfg(target_os = "android")]
        if r.background {
            // No editor to draw: the output's own frames drive playback.
            let wait = if r.draw_in_background(&self.args) {
                BACKGROUND_FRAME
            } else {
                BACKGROUND_IDLE
            };
            let next = [Some(now + wait), r.autosave_due()]
                .into_iter()
                .flatten()
                .min();
            event_loop.set_control_flow(ControlFlow::WaitUntil(next.unwrap_or(now + wait)));
            return;
        }
        let live_due = r.live.wake_at(&r.project, now);
        if r.next_repaint.is_some_and(|t| t <= now) || live_due.is_some_and(|t| t <= now) {
            r.next_repaint = None;
            r.editor_window.window.request_redraw();
        }
        let wake_at = [r.next_repaint, r.autosave_due(), live_due]
            .into_iter()
            .flatten()
            .filter(|&t| t > now)
            .min();
        event_loop.set_control_flow(match wake_at {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.shut_down();
    }

    /// Android takes the window away when the app goes to the background,
    /// or another activity (the file picker) covers it. Blotter keeps
    /// running, and the output on a second display keeps going.
    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "android")]
        if let Some(r) = &mut self.running {
            r.go_to_background();
        }
    }
}

impl App {
    fn shut_down(&mut self) {
        if let Some(mut r) = self.running.take() {
            #[cfg(target_os = "android")]
            {
                if !r.gl.make_current(&r.editor_window) {
                    r.gl.release_current();
                }
                r.display_output = None;
                android::set_attached(false);
            }
            // Save first: closing the output below would record it as closed,
            // and the next launch should reopen it.
            r.autosave();
            r.close_output();
            // Without the editor's surface (Android, in the background)
            // nothing can be current; the GL objects go with the process.
            if r.gl.make_current(&r.editor_window) {
                r.renderer.destroy(&r.glow);
                r.egui.destroy();
            }
        }
    }
}

impl Running {
    fn open_output(&mut self, event_loop: &ActiveEventLoop, monitor: usize) -> Result<(), String> {
        let handle =
            self.monitors.get(monitor).cloned().ok_or_else(|| {
                format!("no monitor {monitor}; there are {}", self.monitors.len())
            })?;
        self.close_output();
        let attributes = app_window("Blotter output")
            .with_fullscreen(Some(Fullscreen::Borderless(Some(handle.clone()))));
        let window = self
            .gl
            .create_window(event_loop, attributes)
            .map_err(|e| format!("could not open output window: {e}"))?;
        window.window.set_cursor_visible(false);
        // Pace frames on the output's vblank; the editor must not also wait.
        self.gl.set_vsync(&window, true);
        self.gl.set_vsync(&self.editor_window, false);
        log::info!(
            "output open on monitor {monitor}: {}",
            monitor_label(&handle)
        );
        self.output = Some(Output { window, monitor });
        self.autosaved_rev = None;
        Ok(())
    }

    /// Follows Android's second display: makes a GL surface for a new one,
    /// and drops the old one first (Android waits for that before it takes
    /// the display's surface away).
    /// Android took the editor's window: drop its surface and keep going.
    #[cfg(target_os = "android")]
    fn go_to_background(&mut self) {
        self.autosave();
        self.gl.drop_surface(&mut self.editor_window);
        self.background = true;
        log::info!("in the background; the output keeps going");
    }

    /// Android gave the editor's window back.
    #[cfg(target_os = "android")]
    fn come_back(&mut self) {
        if !self.background {
            return;
        }
        if let Err(e) = self.gl.restore_surface(&mut self.editor_window) {
            log::error!("could not draw the editor again: {e}");
            return;
        }
        self.background = false;
        android::forget_camera_permission();
        // The output paces frames when there is one; else the editor does.
        let editor_vsync = self.display_output.is_none();
        self.gl.set_vsync(&self.editor_window, editor_vsync);
        self.gl.make_current(&self.editor_window);
        self.update_title();
        self.editor_window.window.request_redraw();
        log::info!("back in the foreground");
    }

    /// One frame of the output while the editor is hidden: inputs, show
    /// control and scenes as usual, then the second display. False if there
    /// is no second display to draw.
    #[cfg(target_os = "android")]
    fn draw_in_background(&mut self, args: &Args) -> bool {
        self.sync_android();
        let Some(output) = &self.display_output else {
            return false;
        };
        if !self.gl.make_current(output) {
            return false;
        }
        self.update_inputs();
        self.update_lost();
        self.sync_osc();
        self.sync_remote();
        self.publish_remote_state();
        let ready = self.files_ready();
        if self.live.tick(&mut self.project, Instant::now(), ready) {
            self.mark_changed();
            self.autosaved_rev = None;
        }
        self.draw_output(args, false);
        true
    }

    /// Picks up what changed on the Java side: the second display, and the
    /// file picker's answer.
    #[cfg(target_os = "android")]
    fn sync_android(&mut self) {
        self.sync_display_output();
        if let Some((dialog, answer)) = android::take_file_answer() {
            match answer {
                Ok(path) => self.dialog_closed(dialog, path),
                Err(e) => {
                    self.dialog_open = false;
                    self.notify(e);
                }
            }
        }
    }

    #[cfg(target_os = "android")]
    fn sync_display_output(&mut self) {
        let (generation, window) = android::current();
        if generation == self.display_generation {
            return;
        }
        self.display_generation = generation;
        if self.display_output.take().is_some() && !self.gl.make_current(&self.editor_window) {
            self.gl.release_current();
        }
        android::set_attached(false);
        let Some(window) = window else {
            self.gl.set_vsync(&self.editor_window, true);
            log::info!("output closed: the second display went away");
            return;
        };
        let handle = winit::raw_window_handle::RawWindowHandle::AndroidNdk(
            winit::raw_window_handle::AndroidNdkWindowHandle::new(window.native.ptr().cast()),
        );
        let size = window.size;
        let name = window.name.clone();
        match self.gl.create_native_window(window, handle, size) {
            Ok(w) => {
                self.gl.set_vsync(&w, true);
                self.gl.set_vsync(&self.editor_window, false);
                self.display_output = Some(w);
                android::set_attached(true);
                log::info!("output open on {name}");
            }
            Err(e) => log::error!("could not draw on {name}: {e}"),
        }
        self.gl.make_current(&self.editor_window);
    }

    fn set_show_mode(&mut self, on: bool) {
        if self.show_mode != on {
            self.show_mode = on;
            log::info!("show mode {}", if on { "on" } else { "off" });
            self.autosaved_rev = None;
        }
    }

    fn close_output(&mut self) {
        if self.output.is_some() {
            // Never leave the context current on a surface that is being destroyed.
            self.gl.make_current(&self.editor_window);
            self.output = None;
            self.gl.set_vsync(&self.editor_window, true);
            self.editor_window.window.request_redraw();
            self.autosaved_rev = None;
            log::info!("output closed");
        }
    }

    /// Every surface being drawn: the project's, and during a fade the
    /// ones it fades from.
    fn shown_surfaces(&self) -> impl Iterator<Item = &Surface> {
        let from = self.live.fade.iter().flat_map(|f| f.from.surfaces.iter());
        self.project.surfaces.iter().chain(from)
    }

    /// The sources of the surfaces that may be drawn, with what they show
    /// while lost, so that is ready the moment it is needed.
    fn shown_sources(&self) -> impl Iterator<Item = &Source> {
        self.shown_surfaces().flat_map(|s| {
            let fallback = match &s.when_lost {
                blotter_core::WhenLost::Show(other) => Some(other),
                _ => None,
            };
            std::iter::once(&s.source).chain(fallback)
        })
    }

    /// Tells the renderer which sources are lost, and logs changes: the log
    /// is what is left to read after an unattended night.
    fn update_lost(&mut self) {
        let present: BTreeSet<String> = self
            .inputs
            .pipewire_sources()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let is_present = |node: &str| present.contains(node);
        let mut lost = BTreeSet::new();
        for source in self.shown_surfaces().map(|s| &s.source) {
            if let Some(key) = source_key(source)
                && let SourceStatus::Lost(why) =
                    source_status(&self.inputs, &self.renderer, source, &is_present)
            {
                if !self.lost.contains(&key) {
                    log::warn!("source lost: {key}: {why}");
                }
                lost.insert(key);
            }
        }
        for key in self.lost.difference(&lost) {
            log::info!("source back: {key}");
        }
        if lost != self.lost {
            self.renderer.set_lost_sources(lost.clone());
            self.lost = lost;
        }
    }

    /// Recalls a scene (from the editor, a shortcut or remote control).
    fn recall_scene(&mut self, id: SceneId, fade: Option<f32>) {
        if self
            .live
            .recall(&mut self.project, id, fade, Instant::now())
        {
            self.mark_changed();
            // The session remembers the active scene.
            self.autosaved_rev = None;
        }
    }

    fn step_scene(&mut self, step: isize) {
        if self.live.step(&mut self.project, step, Instant::now()) {
            self.mark_changed();
            self.autosaved_rev = None;
        }
    }

    fn set_master(&mut self, level: f32) {
        self.live.master = level.clamp(0.0, 1.0);
        // Session state: saved once the fader rests.
        self.autosaved_rev = None;
        self.last_change = Instant::now();
    }

    fn set_blackout(&mut self, on: bool) {
        if self.live.blackout != on {
            log::info!("blackout {}", if on { "on" } else { "off" });
            self.live.blackout = on;
        }
    }

    /// A change of look from a controller: fader moves merge into one undo step.
    fn live_edit(&mut self, cmd: Command) {
        let rest = self.apply(vec![EditorAction::Continue(cmd)]);
        debug_assert!(rest.is_empty());
    }

    /// Starts, moves or stops the OSC listener to match the project.
    fn sync_osc(&mut self) {
        let wanted = self.project.control.osc_port;
        if self.osc.as_ref().map(|o| o.port) == wanted {
            return;
        }
        self.osc = None;
        let Some(port) = wanted else {
            self.osc_status = None;
            self.osc_failed = None;
            return;
        };
        if self.osc_failed == Some(port) {
            return;
        }
        let proxy = self.proxy.clone();
        match OscServer::start(port, move |cmd| {
            let _ = proxy.send_event(UserEvent::Control(ControlEvent::Osc(cmd)));
        }) {
            Ok(server) => {
                self.osc = Some(server);
                self.osc_status = Some(format!("Listening on port {port}"));
                self.osc_failed = None;
            }
            Err(e) => {
                log::error!("{e}");
                self.osc_status = Some(e);
                self.osc_failed = Some(port);
            }
        }
    }

    /// Starts, stops or moves the phone remote to match the project.
    fn sync_remote(&mut self) {
        let control = &self.project.control;
        let wanted = control
            .remote_port
            .filter(|_| !control.remote_key.is_empty())
            .map(|port| (port, control.remote_key.clone()));
        let running = self.remote.as_ref().map(|r| (r.port, r.key.clone()));
        if running == wanted {
            if self.remote.is_some()
                && self
                    .remote_urls_at
                    .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
            {
                self.refresh_remote_urls();
            }
            return;
        }
        self.remote = None;
        self.remote_urls.clear();
        let Some((port, key)) = wanted else {
            self.remote_status = None;
            self.remote_failed = None;
            return;
        };
        if self.remote_failed == Some(port) {
            return;
        }
        let proxy = self.proxy.clone();
        let started = RemoteServer::start(port, key, self.remote_state.clone(), move |cmd| {
            let _ = proxy.send_event(UserEvent::Control(ControlEvent::Osc(cmd)));
        });
        match started {
            Ok(server) => {
                self.remote = Some(server);
                self.remote_status = None;
                self.remote_failed = None;
                self.refresh_remote_urls();
            }
            Err(e) => {
                log::error!("{e}");
                self.remote_status = Some(e);
                self.remote_failed = Some(port);
            }
        }
    }

    fn refresh_remote_urls(&mut self) {
        self.remote_urls_at = Some(Instant::now());
        let Some(remote) = &self.remote else { return };
        let mut addresses: Vec<std::net::Ipv4Addr> = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|i| !i.is_loopback())
            .filter_map(|i| match i.ip() {
                std::net::IpAddr::V4(ip) if !ip.is_link_local() => Some(ip),
                _ => None,
            })
            .collect();
        // Home and venue networks first; VPNs and the like after.
        addresses.sort_by_key(|ip| (!ip.is_private(), *ip));
        addresses.dedup();
        let urls: Vec<String> = addresses
            .into_iter()
            .map(|ip| format!("http://{ip}:{}/?k={}", remote.port, remote.key))
            .collect();
        if urls.is_empty() {
            self.remote_status = Some("No network connection".into());
        } else if self.remote_status.as_deref() == Some("No network connection") {
            self.remote_status = None;
        }
        self.remote_urls = urls;
    }

    /// Updates what the phone remote shows.
    fn publish_remote_state(&mut self) {
        if self.remote.is_none() {
            return;
        }
        let present: BTreeSet<String> = self
            .inputs
            .pipewire_sources()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let is_present = |node: &str| present.contains(node);
        let surfaces: Vec<serde_json::Value> = self
            .project
            .surfaces
            .iter()
            .rev()
            .map(|s| {
                let (status, why) = if !s.source.can_be_lost() {
                    ("builtin", None)
                } else {
                    match source_status(&self.inputs, &self.renderer, &s.source, &is_present) {
                        SourceStatus::Live => ("live", None),
                        SourceStatus::Starting => ("starting", None),
                        SourceStatus::Lost(why) => ("lost", Some(why)),
                    }
                };
                serde_json::json!({
                    "name": s.name,
                    "opacity": s.opacity,
                    "visible": s.visible,
                    "status": status,
                    "why": why,
                })
            })
            .collect();
        let scenes: Vec<serde_json::Value> = self
            .project
            .scenes
            .iter()
            .map(|s| serde_json::json!({ "name": s.name, "active": Some(s.id) == self.live.active_scene }))
            .collect();
        let next_in = self
            .live
            .cycle_due(&self.project)
            .map(|t| t.saturating_duration_since(Instant::now()).as_secs_f32());
        let videos = self
            .project
            .surfaces
            .iter()
            .any(|s| matches!(s.source, Source::Video { .. }));
        let state = serde_json::json!({
            "project": self.project_name(),
            "show_mode": self.show_mode,
            "scenes": scenes,
            "cycle": self.project.scene_settings.cycle,
            "next_in": next_in,
            "master": self.live.master,
            "blackout": self.live.blackout,
            "videos": videos,
            "surfaces": surfaces,
        })
        .to_string();
        if let Ok(mut shared) = self.remote_state.lock()
            && *shared != state
        {
            *shared = state;
        }
    }

    fn handle_control(&mut self, event: ControlEvent) {
        match event {
            ControlEvent::Midi(ev) => {
                if let Some(action) = self.learning.take() {
                    if matches!(ev.input, MidiInput::Note { .. }) && ev.value == 0 {
                        // A key released: wait for a press.
                        self.learning = Some(action);
                        return;
                    }
                    log::info!("MIDI {} bound to {}", ev.input, action.label(&self.project));
                    let mut control = self.project.control.clone();
                    control.midi.retain(|b| b.input != ev.input);
                    control.midi.push(MidiBinding {
                        input: ev.input,
                        action,
                    });
                    let rest =
                        self.apply(vec![EditorAction::Apply(Command::SetControl { control })]);
                    debug_assert!(rest.is_empty());
                    // Note the CC's value, so the same move doesn't also fire.
                    self.midi_map.map(&[], ev);
                    return;
                }
                let bindings = self.project.control.midi.clone();
                for (action, level) in self.midi_map.map(&bindings, ev) {
                    self.control_action(action, level);
                }
            }
            ControlEvent::Osc(cmd) => self.osc_command(cmd),
        }
    }

    fn control_action(&mut self, action: ControlAction, level: f32) {
        match action {
            ControlAction::RecallScene(id) => self.recall_scene(id, None),
            ControlAction::NextScene => self.step_scene(1),
            ControlAction::PreviousScene => self.step_scene(-1),
            ControlAction::Blackout => self.set_blackout(!self.live.blackout),
            ControlAction::Master => self.set_master(level),
            ControlAction::Opacity(id) => {
                self.live_edit(Command::SetOpacity { id, opacity: level })
            }
            ControlAction::RestartVideos => self.inputs.restart_videos(),
        }
    }

    fn osc_command(&mut self, cmd: OscCommand) {
        log::debug!("OSC: {cmd:?}");
        match cmd {
            OscCommand::Scene(scene, fade) => {
                let id = match scene {
                    Ref::Number(n) => n
                        .checked_sub(1)
                        .and_then(|i| self.project.scenes.get(i))
                        .map(|s| s.id),
                    Ref::Name(name) => find_scene(&self.project, &name),
                };
                match id {
                    Some(id) => self.recall_scene(id, fade),
                    None => log::warn!("OSC: no such scene"),
                }
            }
            OscCommand::Step(step) => self.step_scene(step),
            OscCommand::Master(level) => self.set_master(level),
            OscCommand::Blackout(on) => self.set_blackout(on.unwrap_or(!self.live.blackout)),
            OscCommand::Fade(seconds) => {
                let mut settings = self.project.scene_settings;
                settings.fade = seconds;
                self.live_edit(Command::SetSceneSettings { settings });
            }
            OscCommand::Cycle(on) => {
                let mut settings = self.project.scene_settings;
                settings.cycle = on.unwrap_or(!settings.cycle);
                let rest = self.apply(vec![EditorAction::Apply(Command::SetSceneSettings {
                    settings,
                })]);
                debug_assert!(rest.is_empty());
            }
            OscCommand::Opacity(surface, opacity) => {
                if let Some(id) = self.find_surface(&surface) {
                    self.live_edit(Command::SetOpacity { id, opacity });
                }
            }
            OscCommand::RestartVideos => self.inputs.restart_videos(),
            OscCommand::Visible(surface, visible) => {
                if let Some(id) = self.find_surface(&surface) {
                    let rest = self.apply(vec![EditorAction::Apply(Command::SetVisible {
                        id,
                        visible,
                    })]);
                    debug_assert!(rest.is_empty());
                }
            }
        }
    }

    /// A surface by name, or by number as listed in the editor (top first).
    fn find_surface(&self, surface: &Ref) -> Option<SurfaceId> {
        let found = match surface {
            Ref::Number(n) => n
                .checked_sub(1)
                .and_then(|i| self.project.surfaces.iter().rev().nth(i)),
            Ref::Name(name) => self
                .project
                .surfaces
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(name)),
        };
        if found.is_none() {
            log::warn!("OSC: no surface {surface:?}");
        }
        found.map(|s| s.id)
    }

    /// Whether Blotter may use cameras. On Android, asks once per run (the
    /// first time a camera is shown) if not yet allowed. Elsewhere the
    /// system asks by itself when a camera is opened (macOS), or doesn't.
    fn camera_permitted(&mut self) -> bool {
        #[cfg(target_os = "android")]
        {
            if android::camera_permitted() {
                return true;
            }
            if !self.asked_camera {
                self.asked_camera = true;
                android::request_camera_permission();
            }
            false
        }
        #[cfg(not(target_os = "android"))]
        true
    }

    /// Uploads new video frames and starts or stops streams to match the project.
    fn update_inputs(&mut self) {
        let wanted: BTreeSet<String> = self
            .shown_sources()
            .filter_map(|s| match s {
                Source::PipeWire { node } => Some(node.clone()),
                _ => None,
            })
            .collect();
        if wanted != self.wanted {
            self.inputs.set_pipewire_wanted(wanted.clone());
            self.wanted = wanted;
        }
        let cameras: BTreeSet<String> = self
            .shown_sources()
            .filter_map(|s| match s {
                Source::Camera { id } => Some(id.clone()),
                _ => None,
            })
            .collect();
        let permitted = !cameras.is_empty() && self.camera_permitted();
        if (&cameras, permitted) != (&self.wanted_cameras.0, self.wanted_cameras.1) {
            self.inputs.set_cameras_wanted(cameras.clone(), permitted);
            self.wanted_cameras = (cameras, permitted);
        }

        let project_dir = self.project_path.as_deref().and_then(Path::parent);
        let (mut images, mut videos) = (WantedFiles::new(), WantedVideos::new());
        for source in self.shown_sources() {
            match source {
                Source::Image { path } => {
                    images.insert(path.clone(), file_candidates(path, project_dir));
                }
                // A file on several surfaces plays once, as the first says.
                Source::Video { path, playback } => {
                    let p = playback.clamped();
                    let settings = PlaybackSettings {
                        speed: f64::from(p.speed),
                        start: f64::from(p.start),
                        end: p.end.map(f64::from),
                        looping: p.looping,
                    };
                    videos
                        .entry(path.clone())
                        .or_insert_with(|| (file_candidates(path, project_dir), settings));
                }
                _ => {}
            }
        }
        if images != self.wanted_images {
            self.inputs.set_images_wanted(images.clone());
            self.wanted_images = images;
        }
        if videos != self.wanted_videos {
            self.inputs.set_videos_wanted(videos.clone());
            self.wanted_videos = videos;
        }

        let keys: BTreeSet<String> = self.shown_sources().filter_map(source_key).collect();
        self.renderer.retain_sources(&self.glow, &keys);
        for (input, frame) in self.inputs.take_frames() {
            let source = match input {
                InputKey::PipeWire(node) => Source::PipeWire { node },
                InputKey::Camera(id) => Source::Camera { id },
                InputKey::Image(path) => Source::Image { path },
                InputKey::Video(path) => Source::Video {
                    path,
                    playback: Default::default(),
                },
            };
            let Some(key) = source_key(&source) else {
                continue;
            };
            if !keys.contains(&key) {
                continue;
            }
            let frame_ref = FrameRef {
                width: frame.width,
                height: frame.height,
                bgr: frame.format.is_bgr(),
                opaque: frame.format.is_opaque(),
                data: &frame.data,
            };
            self.renderer.update_source(&self.glow, &key, frame_ref);
            self.video_frames += 1;
        }
    }

    /// Draws the editor and, if open, the output. In smoke-test mode, returns
    /// `Some(passed)` once the test has run.
    fn redraw(&mut self, event_loop: &ActiveEventLoop, args: &Args) -> Option<bool> {
        if !self.gl.make_current(&self.editor_window) {
            return None;
        }
        #[cfg(target_os = "android")]
        self.sync_android();
        self.update_inputs();
        self.update_lost();
        self.sync_osc();
        self.sync_remote();
        self.publish_remote_state();
        let ready = self.files_ready();
        if self.live.tick(&mut self.project, Instant::now(), ready) {
            self.mark_changed();
            self.autosaved_rev = None;
        }
        self.monitors = event_loop.available_monitors().collect();

        let (actions, preview) = self.run_editor_ui();
        let had_actions = !actions.is_empty();
        for action in self.apply(actions) {
            let result = match action {
                EditorAction::OpenOutput(n) => self.open_output(event_loop, n),
                EditorAction::CloseOutput => {
                    self.close_output();
                    Ok(())
                }
                EditorAction::SetShowMode(on) => {
                    self.set_show_mode(on);
                    Ok(())
                }
                EditorAction::RecallScene(id) => {
                    self.recall_scene(id, None);
                    Ok(())
                }
                EditorAction::StepScene(step) => {
                    self.step_scene(step);
                    Ok(())
                }
                EditorAction::SetMaster(level) => {
                    self.set_master(level);
                    Ok(())
                }
                EditorAction::SetBlackout(on) => {
                    self.set_blackout(on);
                    Ok(())
                }
                EditorAction::LearnMidi(action) => {
                    self.learning = action;
                    Ok(())
                }
                EditorAction::RestartVideos => {
                    self.inputs.restart_videos();
                    Ok(())
                }
                EditorAction::SetAutostart(on) => {
                    if let Err(e) = autostart::set(on) {
                        self.notify(format!("Could not change starting at login: {e}"));
                    }
                    self.autostart = autostart::enabled();
                    Ok(())
                }
                file_action => {
                    self.file_action(file_action);
                    Ok(())
                }
            };
            if let Err(e) = result {
                log::error!("{e}");
            }
        }

        self.update_title();
        let smoke = self.draw_editor(args, preview);
        self.draw_output(args, smoke.is_some());
        if self.live.fade.is_none() {
            self.renderer.release_fade_buffers(&self.glow);
        }

        if had_actions {
            self.editor_window.window.request_redraw();
        }
        smoke
    }

    fn run_editor_ui(&mut self) -> (Vec<EditorAction>, blotter_ui::Preview) {
        // Android shows the output on its second display by itself.
        let monitor_names: Vec<String> = if cfg!(target_os = "android") {
            Vec::new()
        } else {
            self.monitors.iter().map(monitor_label).collect()
        };
        let sources: Vec<SourceChoice> = self
            .inputs
            .pipewire_sources()
            .into_iter()
            .map(|s| SourceChoice {
                name: s.name,
                description: s.description,
            })
            .collect();
        let cameras: Vec<SourceChoice> = self
            .inputs
            .camera_sources()
            .into_iter()
            .map(|s| SourceChoice {
                name: s.name,
                description: s.description,
            })
            .collect();
        let project_name = self.project_name();
        let midi_ports = self.midi.as_ref().map(Midi::ports).unwrap_or_default();
        #[cfg(target_os = "android")]
        let display_size = self.display_output.as_ref().map(|o| o.window.size);
        #[cfg(target_os = "android")]
        let output_note = Some(match &self.display_output {
            Some(o) => format!("Projector output on {}", o.window.name),
            None => "Connect a second display (HDMI, USB-C or wireless) for the projector \
                     output"
                .to_owned(),
        });
        #[cfg(not(target_os = "android"))]
        let output_note: Option<String> = None;
        #[cfg(not(target_os = "android"))]
        let display_size = None;
        let output_size = self
            .output
            .as_ref()
            .map(|o| o.window.window.inner_size())
            .or(display_size)
            .filter(|s| s.width > 0 && s.height > 0)
            .map_or([1920.0, 1080.0], |s| [s.width as f32, s.height as f32]);
        let info = EditorInfo {
            can_undo: self.history.can_undo(),
            can_redo: self.history.can_redo(),
            status: &self.status,
            pipewire_sources: &sources,
            camera_sources: &cameras,
            monitors: &monitor_names,
            output_monitor: self.output.as_ref().map(|o| o.monitor),
            output_size,
            project_name: &project_name,
            dirty: self.is_dirty(),
            notice: self.notice.as_deref(),
            source_status: &|source| {
                source_status(&self.inputs, &self.renderer, source, &|node| {
                    sources.iter().any(|c| c.name == node)
                })
            },
            source_size: &|source| {
                let (w, h) = self.renderer.source_size(source)?;
                (w > 0 && h > 0).then_some([w as f32, h as f32])
            },
            show_mode: self.show_mode,
            active_scene: self.live.active_scene,
            next_scene_in: self
                .live
                .cycle_due(&self.project)
                .map(|t| t.saturating_duration_since(Instant::now()).as_secs_f32()),
            master: self.live.master,
            blackout: self.live.blackout,
            osc_status: self.osc_status.as_deref(),
            midi_ports: &midi_ports,
            learning: self.learning.as_ref(),
            autostart: self.autostart,
            remote_status: self.remote_status.as_deref(),
            remote_urls: &self.remote_urls,
            output_note: output_note.as_deref(),
        };
        let nothing = blotter_ui::Preview {
            clip: egui::Rect::NOTHING,
            canvas: egui::Rect::NOTHING,
        };
        let mut result = (Vec::new(), nothing);
        self.egui.run(&self.editor_window.window, |ui| {
            result = self.editor.show(ui, &self.project, &info);
            if info.next_scene_in.is_some() {
                // Keep the countdown to the next scene ticking.
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
        });
        result
    }

    /// Draws and presents the editor window. Returns the smoke-test result
    /// if this is the frame that decides it.
    fn draw_editor(&mut self, args: &Args, preview: blotter_ui::Preview) -> Option<bool> {
        self.gl.make_current(&self.editor_window);
        let size = self.editor_window.window.inner_size();
        let ppp = self.egui.egui_ctx.pixels_per_point();
        let viewport = Viewport {
            x: (preview.clip.min.x * ppp).round() as i32,
            y: size.height as i32 - (preview.clip.max.y * ppp).round() as i32,
            width: (preview.clip.width() * ppp).round() as i32,
            height: (preview.clip.height() * ppp).round() as i32,
        };
        let (clip, canvas) = (preview.clip, preview.canvas);
        let view = View {
            offset: [
                (canvas.min.x - clip.min.x) / clip.width(),
                (canvas.min.y - clip.min.y) / clip.height(),
            ],
            scale: [
                canvas.width() / clip.width(),
                canvas.height() / clip.height(),
            ],
        };

        // SAFETY: our context is current on this thread.
        unsafe {
            self.glow
                .viewport(0, 0, size.width as i32, size.height as i32);
            self.glow.clear_color(0.1, 0.1, 0.1, 1.0);
            self.glow.clear(glow::COLOR_BUFFER_BIT);
        }
        let source = self
            .editor
            .showing_source(&self.project)
            .and_then(|id| self.project.surface(id))
            .map(|s| s.source.clone());
        match source {
            Some(source) => self
                .renderer
                .draw_source(&self.glow, &source, viewport, view),
            None => draw_project(
                &mut self.renderer,
                &self.glow,
                &self.live,
                &self.project,
                viewport,
                view,
            ),
        }
        self.frames_drawn += 1;

        let ready = args.smoke_frames.is_some_and(|n| self.frames_drawn >= n)
            && (args.pipewire.is_none() || self.video_frames > 0)
            && self.files_ready();
        let smoke = ready.then(|| centre_pixel_lit(&self.glow, viewport));

        self.egui.paint(&self.editor_window.window);
        if smoke.is_some()
            && let Some(path) = &args.dump_frame
        {
            dump(&self.glow, size.width, size.height, path);
        }
        self.gl.swap_buffers(&self.editor_window);
        smoke
    }

    fn draw_output(&mut self, args: &Args, last_smoke_frame: bool) {
        let dump_to = args
            .dump_frame
            .as_deref()
            .filter(|_| last_smoke_frame)
            .map(output_dump_path);
        let outlines_on = self.editor.projector_outlines();
        let selected = self.editor.selected();
        if let Some(output) = &self.output {
            let size = output.window.window.inner_size();
            draw_output_to(
                &self.gl,
                &mut self.renderer,
                &self.glow,
                &self.live,
                &self.project,
                (outlines_on, selected),
                &output.window,
                size,
                dump_to.as_deref(),
            );
        }
        #[cfg(target_os = "android")]
        if let Some(output) = &self.display_output {
            let size = output.window.size;
            draw_output_to(
                &self.gl,
                &mut self.renderer,
                &self.glow,
                &self.live,
                &self.project,
                (outlines_on, selected),
                output,
                size,
                None,
            );
        }
        self.gl.make_current(&self.editor_window);
    }

    /// Every image, video and camera the project uses has a picture or has
    /// failed, so the smoke test judges the real picture, not the
    /// placeholder.
    fn files_ready(&self) -> bool {
        let images = self
            .wanted_images
            .keys()
            .map(|path| Source::Image { path: path.clone() });
        let videos = self.wanted_videos.keys().map(|path| Source::Video {
            path: path.clone(),
            playback: Default::default(),
        });
        let cameras = (self.wanted_cameras.0.iter()).map(|id| Source::Camera { id: id.clone() });
        images.chain(videos).chain(cameras).all(|source| {
            let input = match &source {
                Source::Image { path } => InputKey::Image(path.clone()),
                Source::Video { path, .. } => InputKey::Video(path.clone()),
                Source::Camera { id } => InputKey::Camera(id.clone()),
                _ => return true,
            };
            source_key(&source).is_some_and(|k| self.renderer.has_source(&k))
                || self.inputs.error(&input).is_some()
        })
    }

    /// Applies project edits and returns the other actions (output and file)
    /// for the caller.
    fn apply(&mut self, actions: Vec<EditorAction>) -> Vec<EditorAction> {
        let mut deferred = Vec::new();
        for action in actions {
            let result = match action {
                EditorAction::Apply(cmd) | EditorAction::Continue(cmd)
                    if self.show_mode && cmd.changes_mapping() =>
                {
                    log::warn!("show mode: the mapping can't be changed");
                    Ok(false)
                }
                EditorAction::Undo | EditorAction::Redo if self.show_mode => Ok(false),
                EditorAction::Apply(cmd) => {
                    self.history.apply(&mut self.project, cmd).map(|()| true)
                }
                EditorAction::Continue(cmd) => self
                    .history
                    .apply_merging(&mut self.project, cmd)
                    .map(|()| true),
                EditorAction::Undo => Ok(self.history.undo(&mut self.project)),
                EditorAction::Redo => Ok(self.history.redo(&mut self.project)),
                other => {
                    deferred.push(other);
                    Ok(false)
                }
            };
            match result {
                Ok(true) => self.mark_changed(),
                Ok(false) => {}
                Err(e) => log::warn!("command rejected: {e}"),
            }
        }
        deferred
    }
}

/// Draws the project, crossfading while a scene change runs.
fn draw_project(
    renderer: &mut Renderer,
    gl: &glow::Context,
    live: &Live,
    project: &Project,
    viewport: Viewport,
    view: View,
) {
    match live.fading(Instant::now()) {
        Some((from, t)) => renderer.draw_fade(gl, from, project, t, viewport, view),
        None => renderer.draw(gl, project, viewport, view),
    }
    renderer.draw_level(gl, viewport, view, live.level());
}

/// A scene by its number in the list (1 = first) or its name.
fn find_scene(project: &Project, wanted: &str) -> Option<SceneId> {
    if let Ok(n) = wanted.parse::<usize>() {
        return project.scenes.get(n.checked_sub(1)?).map(|s| s.id);
    }
    project
        .scenes
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(wanted))
        .map(|s| s.id)
}

/// Surface outlines for lining up on the projector: white, with the selected
/// surface yellow, thicker, and marked at its corners.
fn outlines(
    project: &Project,
    selected: Option<SurfaceId>,
    size: winit::dpi::PhysicalSize<u32>,
) -> Vec<Outline> {
    const YELLOW: [f32; 4] = [1.0, 0.78, 0.0, 1.0];
    const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 0.8];
    let mut out = Vec::new();
    for s in project.drawn_surfaces() {
        let Some(h) = s.homography() else { continue };
        let is_selected = Some(s.id) == selected;
        let points = s
            .mesh
            .outline(12)
            .into_iter()
            .filter_map(|p| h.apply(p))
            .collect();
        out.push(Outline {
            points,
            color: if is_selected { YELLOW } else { WHITE },
            width: if is_selected { 4.0 } else { 2.0 },
        });
        if is_selected {
            // A small square around each corner.
            let (hw, hh) = (
                12.0 / size.width.max(1) as f32,
                12.0 / size.height.max(1) as f32,
            );
            for c in s.corners {
                out.push(Outline {
                    points: vec![
                        blotter_core::Vec2::new(c.x - hw, c.y - hh),
                        blotter_core::Vec2::new(c.x + hw, c.y - hh),
                        blotter_core::Vec2::new(c.x + hw, c.y + hh),
                        blotter_core::Vec2::new(c.x - hw, c.y + hh),
                    ],
                    color: YELLOW,
                    width: 3.0,
                });
            }
        }
    }
    out
}

/// Turns off sRGB encoding of framebuffer writes. Blotter passes colours
/// through untouched, but some window systems (Mesa on X11) hand out sRGB
/// framebuffers, and GLES encodes for them by default, which washes the image
/// out. Desktop GL leaves encoding off unless asked, so this is a no-op there.
fn disable_srgb_writes(gl: &glow::Context, flavor: blotter_render::GlFlavor) {
    let can_disable = flavor == blotter_render::GlFlavor::Core33
        || gl
            .supported_extensions()
            .contains("GL_EXT_sRGB_write_control");
    if can_disable {
        // SAFETY: the context is current.
        unsafe { gl.disable(glow::FRAMEBUFFER_SRGB) };
    } else {
        log::warn!("cannot turn off sRGB framebuffer encoding; colours may look washed out");
    }
}

fn monitor_label(m: &MonitorHandle) -> String {
    let size = m.size();
    format!(
        "{} ({}×{})",
        m.name().unwrap_or_else(|| "unnamed".into()),
        size.width,
        size.height
    )
}

/// Draws the finished picture on an output window and presents it.
#[allow(clippy::too_many_arguments)]
fn draw_output_to<W>(
    gl: &Gl,
    renderer: &mut Renderer,
    glow: &glow::Context,
    live: &Live,
    project: &Project,
    (outlines_on, selected): (bool, Option<SurfaceId>),
    window: &GlWindow<W>,
    size: winit::dpi::PhysicalSize<u32>,
    dump_to: Option<&Path>,
) {
    if !gl.make_current(window) {
        return;
    }
    let viewport = Viewport {
        x: 0,
        y: 0,
        width: size.width as i32,
        height: size.height as i32,
    };
    draw_project(renderer, glow, live, project, viewport, View::FULL);
    if outlines_on {
        let outlines = outlines(project, selected, size);
        renderer.draw_outlines(glow, &outlines, viewport);
    }
    if let Some(path) = dump_to {
        dump(glow, size.width, size.height, path);
    }
    gl.swap_buffers(window);
}

fn output_dump_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map_or_else(|| "frame".into(), |s| s.to_string_lossy());
    path.with_file_name(format!("{stem}-output.png"))
}

/// Reads the pixel at the centre of `viewport` and reports whether something
/// bright was drawn there. The "no signal" fill is deliberately darker than
/// the threshold, so a source that never delivered a frame fails.
fn centre_pixel_lit(gl: &glow::Context, viewport: Viewport) -> bool {
    let mut px = [0u8; 4];
    // SAFETY: reads one RGBA8 pixel into a 4-byte buffer on a current context.
    unsafe {
        gl.read_pixels(
            viewport.x + viewport.width / 2,
            viewport.y + viewport.height / 2,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut px)),
        );
    }
    log::info!("preview centre pixel: {px:?}");
    px[..3].iter().any(|&c| c > 60)
}

fn dump(gl: &glow::Context, width: u32, height: u32, path: &Path) {
    match save_frame(gl, width, height, path) {
        Ok(()) => log::info!("saved frame to {}", path.display()),
        Err(e) => log::error!("could not save frame to {}: {e}", path.display()),
    }
}

/// Reads the whole back buffer of the current surface and writes it as an RGB PNG.
fn save_frame(
    gl: &glow::Context,
    width: u32,
    height: u32,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let (w, h) = (width as usize, height as usize);
    let mut rgba = vec![0u8; w * h * 4];
    // SAFETY: the buffer holds exactly width * height RGBA8 pixels.
    unsafe {
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        gl.read_pixels(
            0,
            0,
            width as i32,
            height as i32,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut rgba)),
        );
    }
    // GL rows run bottom-up; PNG rows run top-down. Drop alpha: it is not
    // meaningful for a window's back buffer.
    let mut rgb = Vec::with_capacity(w * h * 3);
    for row in rgba.chunks_exact(w * 4).rev() {
        for px in row.as_chunks::<4>().0 {
            rgb.extend_from_slice(&px[..3]);
        }
    }
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&rgb)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_dump_path_adds_suffix() {
        assert_eq!(
            output_dump_path(Path::new("out/frame.png")),
            Path::new("out/frame-output.png")
        );
    }
}
