//! Blotter's executable: owns the windows, the GL context and the event loop.

mod args;
mod gl_window;

use std::sync::Arc;
use std::time::{Duration, Instant};

use blotter_core::{History, Project};
use blotter_render::{Renderer, Viewport};
use blotter_ui::{Editor, EditorAction, EditorInfo};
use glow::HasContext;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::args::Args;
use crate::gl_window::GlWindow;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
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

    let event_loop = EventLoop::<RepaintRequest>::with_user_event()
        .build()
        .expect("could not create event loop");
    let proxy = event_loop.create_proxy();
    let mut app = App {
        args,
        proxy,
        running: None,
        exit_code: 0,
    };
    if let Err(e) = event_loop.run_app(&mut app) {
        log::error!("event loop error: {e}");
        std::process::exit(1);
    }
    std::process::exit(app.exit_code);
}

/// Sent by egui (possibly from another thread) when it wants a repaint.
struct RepaintRequest {
    delay: Duration,
}

struct App {
    args: Args,
    proxy: EventLoopProxy<RepaintRequest>,
    running: Option<Running>,
    exit_code: i32,
}

/// Everything that exists while the editor window is open.
struct Running {
    window: GlWindow,
    gl: Arc<glow::Context>,
    egui: egui_glow::EguiGlow,
    renderer: Renderer,
    editor: Editor,
    project: Project,
    history: History,
    status: String,
    frames: u64,
    next_repaint: Option<Instant>,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, msg: &str) {
        log::error!("{msg}");
        self.exit_code = 1;
        event_loop.exit();
    }
}

impl ApplicationHandler<RepaintRequest> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.running.is_some() {
            return;
        }
        let window = match GlWindow::new(event_loop, self.args.force_gles) {
            Ok(w) => w,
            Err(e) => return self.fail(event_loop, &format!("could not open a GL window: {e}")),
        };
        let gl = Arc::new(window.load_glow());
        // SAFETY: the context was made current in GlWindow::new.
        let status = unsafe {
            format!(
                "{} · {}",
                gl.get_parameter_string(glow::VERSION),
                gl.get_parameter_string(glow::RENDERER)
            )
        };
        log::info!("GL: {status} ({:?})", window.flavor);

        let renderer = match Renderer::new(&gl, window.flavor) {
            Ok(r) => r,
            Err(e) => return self.fail(event_loop, &format!("renderer setup failed: {e}")),
        };
        let egui = egui_glow::EguiGlow::new(event_loop, gl.clone(), None, None, true);
        let proxy = self.proxy.clone();
        egui.egui_ctx.set_request_repaint_callback(move |info| {
            // Fails only if the event loop has exited, when there is nothing to repaint.
            let _ = proxy.send_event(RepaintRequest { delay: info.delay });
        });

        self.running = Some(Running {
            window,
            gl,
            egui,
            renderer,
            editor: Editor::default(),
            project: Project::with_default_surface(),
            history: History::default(),
            status,
            frames: 0,
            next_repaint: None,
        });
        if let Some(r) = &self.running {
            r.window.window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(r) = &mut self.running else { return };
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                r.window.resize(size);
                r.window.window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                let smoke_result = r.redraw(&self.args);
                if let Some(ok) = smoke_result {
                    if ok {
                        log::info!("smoke test passed after {} frames", r.frames);
                    } else {
                        self.exit_code = 1;
                        log::error!("smoke test failed: preview centre pixel is black");
                    }
                    event_loop.exit();
                }
            }
            other => {
                let response = r.egui.on_window_event(&r.window.window, &other);
                if response.repaint {
                    r.window.window.request_redraw();
                }
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: RepaintRequest) {
        let Some(r) = &mut self.running else { return };
        if let Some(at) = Instant::now().checked_add(event.delay) {
            r.next_repaint = Some(r.next_repaint.map_or(at, |t| t.min(at)));
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(r) = &mut self.running else { return };
        if self.args.smoke_frames.is_some() {
            r.window.window.request_redraw();
            event_loop.set_control_flow(ControlFlow::Poll);
            return;
        }
        match r.next_repaint {
            Some(t) if t <= Instant::now() => {
                r.next_repaint = None;
                r.window.window.request_redraw();
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            Some(t) => event_loop.set_control_flow(ControlFlow::WaitUntil(t)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(mut r) = self.running.take() {
            r.renderer.destroy(&r.gl);
            r.egui.destroy();
        }
    }
}

impl Running {
    /// Draws one frame. In smoke-test mode, returns `Some(passed)` once the
    /// requested number of frames has been drawn.
    fn redraw(&mut self, args: &Args) -> Option<bool> {
        let info = EditorInfo {
            can_undo: self.history.can_undo(),
            can_redo: self.history.can_redo(),
            status: &self.status,
        };
        let mut actions = Vec::new();
        let mut preview = egui::Rect::NOTHING;
        self.egui.run(&self.window.window, |ui| {
            (actions, preview) = self.editor.show(ui, &self.project, &info);
        });
        let changed = !actions.is_empty();
        self.apply(actions);

        let size = self.window.window.inner_size();
        let ppp = self.egui.egui_ctx.pixels_per_point();
        let viewport = Viewport {
            x: (preview.min.x * ppp).round() as i32,
            y: size.height as i32 - (preview.max.y * ppp).round() as i32,
            width: (preview.width() * ppp).round() as i32,
            height: (preview.height() * ppp).round() as i32,
        };

        // SAFETY: our context is current on this thread.
        unsafe {
            self.gl
                .viewport(0, 0, size.width as i32, size.height as i32);
            self.gl.clear_color(0.1, 0.1, 0.1, 1.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        self.renderer.draw(&self.gl, &self.project, viewport);
        self.frames += 1;

        let smoke = args
            .smoke_frames
            .filter(|&n| self.frames >= n)
            .map(|_| centre_pixel_lit(&self.gl, viewport));

        self.egui.paint(&self.window.window);
        if smoke.is_some()
            && let Some(path) = &args.dump_frame
        {
            match save_frame(&self.gl, size.width, size.height, path) {
                Ok(()) => log::info!("saved frame to {}", path.display()),
                Err(e) => log::error!("could not save frame to {}: {e}", path.display()),
            }
        }
        self.window.swap_buffers();

        if changed {
            self.window.window.request_redraw();
        }
        smoke
    }

    fn apply(&mut self, actions: Vec<EditorAction>) {
        for action in actions {
            let result = match action {
                EditorAction::Apply(cmd) => self.history.apply(&mut self.project, cmd),
                EditorAction::Continue(cmd) => self.history.apply_merging(&mut self.project, cmd),
                EditorAction::Undo => {
                    self.history.undo(&mut self.project);
                    Ok(())
                }
                EditorAction::Redo => {
                    self.history.redo(&mut self.project);
                    Ok(())
                }
            };
            if let Err(e) = result {
                log::warn!("command rejected: {e}");
            }
        }
    }
}

/// Reads the pixel at the centre of `viewport` and reports whether anything
/// was drawn there. The default project has a surface over the centre.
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
    px[..3].iter().any(|&c| c > 20)
}

/// Reads the whole back buffer and writes it as an RGB PNG.
fn save_frame(
    gl: &glow::Context,
    width: u32,
    height: u32,
    path: &std::path::Path,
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
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(std::fs::File::create(path)?),
        width,
        height,
    );
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&rgb)?;
    Ok(())
}
