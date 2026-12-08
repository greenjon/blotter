//! One OpenGL 3.3 core or OpenGL ES 3.0 context shared by several winit
//! windows. Each window has its own surface; the context is made current on
//! whichever window is being drawn.

use std::error::Error;
use std::num::NonZeroU32;

use blotter_render::GlFlavor;
use glutin::config::{Config, ConfigTemplateBuilder, GlConfig};
use glutin::context::{
    ContextApi, ContextAttributesBuilder, GlProfile, NotCurrentGlContext, PossiblyCurrentContext,
    PossiblyCurrentGlContext, Version,
};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{GlSurface, Surface, SwapInterval, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow as _};
use winit::dpi::PhysicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::raw_window_handle::HasWindowHandle;
use winit::window::{Window, WindowAttributes};

pub struct Gl {
    config: Config,
    context: PossiblyCurrentContext,
    pub flavor: GlFlavor,
}

/// A window and its GL surface. Drop it while its [`Gl`] is still alive.
/// `W` is a winit window, or on Android the native window of a second
/// display.
pub struct GlWindow<W = Window> {
    // Field order matters: the surface must drop before the window.
    /// None while Android has taken the window away (in the background).
    surface: Option<Surface<WindowSurface>>,
    pub window: W,
}

impl Gl {
    /// Creates the first window and the context, current on that window.
    /// Tries desktop GL 3.3 core first, then GLES 3.0, unless `force_gles`.
    pub fn new(
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        force_gles: bool,
    ) -> Result<(Self, GlWindow), Box<dyn Error>> {
        let template = ConfigTemplateBuilder::new().with_alpha_size(8);
        let (window, config) = DisplayBuilder::new()
            .with_window_attributes(Some(attributes))
            .build(event_loop, template, pick_config)?;
        let window = window.ok_or("no window was created")?;

        let raw = window.window_handle()?.as_raw();
        let display = config.display();
        let core = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
            .with_profile(GlProfile::Core)
            .build(Some(raw));
        let es = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
            .build(Some(raw));

        // SAFETY: `raw` belongs to `window`, which is alive for this call.
        let (context, flavor) = unsafe {
            let try_es = || {
                display
                    .create_context(&config, &es)
                    .map(|c| (c, GlFlavor::Es30))
            };
            if force_gles {
                try_es()?
            } else {
                match display.create_context(&config, &core) {
                    Ok(c) => (c, GlFlavor::Core33),
                    Err(e) => {
                        log::info!("no GL 3.3 core context ({e}); trying GLES 3.0");
                        try_es()?
                    }
                }
            }
        };

        let surface = create_surface(&config, &window)?;
        let context = context.make_current(&surface)?;
        let gl = Self {
            config,
            context,
            flavor,
        };
        let window = GlWindow {
            surface: Some(surface),
            window,
        };
        gl.set_vsync(&window, true);
        Ok((gl, window))
    }

    /// Creates another window that can be drawn with this context.
    pub fn create_window(
        &self,
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
    ) -> Result<GlWindow, Box<dyn Error>> {
        let window = glutin_winit::finalize_window(event_loop, attributes, &self.config)?;
        let surface = create_surface(&self.config, &window)?;
        Ok(GlWindow {
            surface: Some(surface),
            window,
        })
    }

    /// Makes a GL surface for a native window that isn't winit's (Android's
    /// second display). The caller keeps the window alive for as long as
    /// the returned [`GlWindow`].
    #[cfg(target_os = "android")]
    pub fn create_native_window<W>(
        &self,
        window: W,
        handle: winit::raw_window_handle::RawWindowHandle,
        size: PhysicalSize<u32>,
    ) -> Result<GlWindow<W>, Box<dyn Error>> {
        let (w, h) = (
            NonZeroU32::new(size.width).ok_or("zero width")?,
            NonZeroU32::new(size.height).ok_or("zero height")?,
        );
        let attributes = glutin::surface::SurfaceAttributesBuilder::<WindowSurface>::new()
            .with_srgb(Some(false))
            .build(handle, w, h);
        // SAFETY: the caller keeps the native window alive with the surface.
        let surface = unsafe {
            self.config
                .display()
                .create_window_surface(&self.config, &attributes)?
        };
        Ok(GlWindow {
            surface: Some(surface),
            window,
        })
    }

    /// Drops the window's surface, for when Android takes the window away.
    /// Nothing is current afterwards.
    #[cfg(target_os = "android")]
    pub fn drop_surface(&self, window: &mut GlWindow) {
        self.release_current();
        window.surface = None;
    }

    /// Makes the window's surface again, when Android gives the window back.
    #[cfg(target_os = "android")]
    pub fn restore_surface(&self, window: &mut GlWindow) -> Result<(), Box<dyn Error>> {
        if window.surface.is_none() {
            window.surface = Some(create_surface(&self.config, &window.window)?);
        }
        Ok(())
    }

    /// Leaves no surface current, so one can go away safely.
    #[cfg(target_os = "android")]
    pub fn release_current(&self) {
        if let Err(e) = self.context.make_not_current_in_place() {
            log::warn!("could not release the GL context: {e}");
        }
    }

    /// Directs GL drawing to `window`.
    /// False if that failed, or the window has no surface.
    pub fn make_current<W>(&self, window: &GlWindow<W>) -> bool {
        let Some(surface) = &window.surface else {
            return false;
        };
        match self.context.make_current(surface) {
            Ok(()) => true,
            Err(e) => {
                log::error!("make_current failed: {e}");
                false
            }
        }
    }

    /// Makes `window` current and sets whether its buffer swaps wait for vblank.
    pub fn set_vsync<W>(&self, window: &GlWindow<W>, on: bool) {
        if !self.make_current(window) {
            return;
        }
        let interval = if on {
            SwapInterval::Wait(NonZeroU32::MIN)
        } else {
            SwapInterval::DontWait
        };
        let Some(surface) = &window.surface else {
            return;
        };
        if let Err(e) = surface.set_swap_interval(&self.context, interval) {
            log::warn!("could not set swap interval: {e}");
        }
    }

    /// Loads GL function pointers. The context must be current.
    pub fn load_glow(&self) -> glow::Context {
        let display = self.context.display();
        // SAFETY: the context is current; the loader returns its function pointers.
        unsafe { glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name)) }
    }

    pub fn resize<W>(&self, window: &GlWindow<W>, size: PhysicalSize<u32>) {
        if let (Some(w), Some(h), Some(surface)) = (
            NonZeroU32::new(size.width),
            NonZeroU32::new(size.height),
            &window.surface,
        ) {
            surface.resize(&self.context, w, h);
        }
    }

    /// Presents `window`, which must be current.
    pub fn swap_buffers<W>(&self, window: &GlWindow<W>) {
        let Some(surface) = &window.surface else {
            return;
        };
        if let Err(e) = surface.swap_buffers(&self.context) {
            log::error!("swap_buffers failed: {e}");
        }
    }
}

fn create_surface(
    config: &Config,
    window: &Window,
) -> Result<Surface<WindowSurface>, Box<dyn Error>> {
    // Ask for a linear (non-sRGB) surface. GLES has no switch to turn sRGB
    // encoding off, so an sRGB surface would gamma-encode every pixel twice
    // and wash out the projection.
    let builder =
        glutin::surface::SurfaceAttributesBuilder::<WindowSurface>::new().with_srgb(Some(false));
    let attributes = window.build_surface_attributes(builder)?;
    // SAFETY: the caller keeps the window alive for as long as the surface (GlWindow field order).
    Ok(unsafe {
        config
            .display()
            .create_window_surface(config, &attributes)?
    })
}

/// Prefers configs with more MSAA samples (smoother warped edges), capped at 4.
fn pick_config(configs: Box<dyn Iterator<Item = Config> + '_>) -> Config {
    configs
        .max_by_key(|c| c.num_samples().min(4))
        .expect("the display offered no GL configs")
}
