//! A winit window with an OpenGL 3.3 core or OpenGL ES 3.0 context.

use std::error::Error;
use std::num::NonZeroU32;

use blotter_render::GlFlavor;
use glutin::config::{Config, ConfigTemplateBuilder, GlConfig};
use glutin::context::{
    ContextApi, ContextAttributesBuilder, GlProfile, NotCurrentGlContext, PossiblyCurrentContext,
    Version,
};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{GlSurface, Surface, SwapInterval, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow as _};
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::raw_window_handle::HasWindowHandle;
use winit::window::Window;

pub struct GlWindow {
    // Field order matters: the surface and context must drop before the window.
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    pub window: Window,
    pub flavor: GlFlavor,
}

impl GlWindow {
    /// Opens the editor window and makes its context current. Tries desktop
    /// GL 3.3 core first, then GLES 3.0, unless `force_gles` is set.
    pub fn new(event_loop: &ActiveEventLoop, force_gles: bool) -> Result<Self, Box<dyn Error>> {
        let attributes = Window::default_attributes()
            .with_title("Blotter")
            .with_inner_size(LogicalSize::new(1280.0, 800.0));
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

        // SAFETY: `raw` belongs to `window`, which outlives the context (field order).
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

        let surface_attributes = window.build_surface_attributes(Default::default())?;
        // SAFETY: as above, the window outlives the surface.
        let surface = unsafe { display.create_window_surface(&config, &surface_attributes)? };
        let context = context.make_current(&surface)?;
        if let Err(e) = surface.set_swap_interval(&context, SwapInterval::Wait(NonZeroU32::MIN)) {
            log::warn!("could not enable vsync: {e}");
        }

        Ok(Self {
            surface,
            context,
            window,
            flavor,
        })
    }

    /// Loads GL function pointers for this window's (current) context.
    pub fn load_glow(&self) -> glow::Context {
        let display = self.context.display();
        // SAFETY: the context is current; the loader returns its function pointers.
        unsafe { glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name)) }
    }

    pub fn resize(&self, size: PhysicalSize<u32>) {
        if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
            self.surface.resize(&self.context, w, h);
        }
    }

    pub fn swap_buffers(&self) {
        if let Err(e) = self.surface.swap_buffers(&self.context) {
            log::error!("swap_buffers failed: {e}");
        }
    }
}

/// Prefers configs with more MSAA samples (smoother warped edges), capped at 4.
fn pick_config(configs: Box<dyn Iterator<Item = Config> + '_>) -> Config {
    configs
        .max_by_key(|c| c.num_samples().min(4))
        .expect("the display offered no GL configs")
}
