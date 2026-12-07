//! Crossfades between two looks of the project: each is drawn into its own
//! texture, then the two are mixed into the viewport. Exact for any blend
//! modes and overlaps, which drawing each surface twice would not be.

use glow::HasContext;

use crate::shader;
use crate::{GlFlavor, Viewport};

const VERT: &str = r#"
out vec2 v_uv;
void main() {
    // One triangle that covers the viewport.
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_uv = p;
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const FRAG: &str = r#"
in vec2 v_uv;
uniform sampler2D u_from;
uniform sampler2D u_to;
uniform float u_t;
out vec4 o_color;
void main() {
    o_color = mix(texture(u_from, v_uv), texture(u_to, v_uv), u_t);
}
"#;

/// A texture with a framebuffer to draw into it.
struct Target {
    fbo: glow::Framebuffer,
    texture: glow::Texture,
}

/// The two targets for one viewport size. The editor and the output differ
/// in size, so a few are kept.
struct Targets {
    size: (i32, i32),
    from: Target,
    to: Target,
    /// Frame counter when last used, to free stale ones.
    used: u64,
}

pub(crate) struct Fader {
    program: glow::Program,
    vao: glow::VertexArray,
    u_from: Option<glow::UniformLocation>,
    u_to: Option<glow::UniformLocation>,
    u_t: Option<glow::UniformLocation>,
    targets: Vec<Targets>,
    clock: u64,
}

const MAX_TARGETS: usize = 3;

impl Fader {
    /// # Safety
    /// A GL context must be current.
    pub(crate) unsafe fn new(gl: &glow::Context, flavor: GlFlavor) -> Result<Self, String> {
        unsafe {
            let program = shader::link(gl, flavor, VERT, FRAG)?;
            Ok(Self {
                u_from: gl.get_uniform_location(program, "u_from"),
                u_to: gl.get_uniform_location(program, "u_to"),
                u_t: gl.get_uniform_location(program, "u_t"),
                program,
                // Core profiles need a bound VAO even without attributes.
                vao: gl.create_vertex_array()?,
                targets: Vec::new(),
                clock: 0,
            })
        }
    }

    /// Binds the framebuffers to draw the two sides of a fade into, for a
    /// viewport of this size: `which` 0 is "from", 1 is "to". Drawing then
    /// uses a viewport at the origin. Returns false if they can't be made.
    ///
    /// # Safety
    /// A GL context must be current.
    pub(crate) unsafe fn bind(
        &mut self,
        gl: &glow::Context,
        size: (i32, i32),
        which: usize,
    ) -> bool {
        unsafe {
            let Some(i) = self.targets_for(gl, size) else {
                return false;
            };
            let t = &self.targets[i];
            let target = if which == 0 { &t.from } else { &t.to };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.fbo));
            true
        }
    }

    /// Mixes the two sides into `viewport` of the default framebuffer:
    /// `t` 0 is all "from", 1 all "to".
    ///
    /// # Safety
    /// A GL context must be current, after drawing both sides with [`Self::bind`].
    pub(crate) unsafe fn composite(&mut self, gl: &glow::Context, viewport: Viewport, t: f32) {
        let size = (viewport.width, viewport.height);
        let Some(targets) = self.targets.iter().find(|x| x.size == size) else {
            return;
        };
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(viewport.x, viewport.y, viewport.width, viewport.height);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(viewport.x, viewport.y, viewport.width, viewport.height);
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.program));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(targets.to.texture));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(targets.from.texture));
            gl.uniform_1_i32(self.u_from.as_ref(), 0);
            gl.uniform_1_i32(self.u_to.as_ref(), 1);
            gl.uniform_1_f32(self.u_t.as_ref(), t.clamp(0.0, 1.0));
            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.disable(glow::SCISSOR_TEST);
            gl.enable(glow::BLEND);
        }
    }

    /// The index of the targets for `size`, made if needed.
    ///
    /// # Safety
    /// A GL context must be current.
    unsafe fn targets_for(&mut self, gl: &glow::Context, size: (i32, i32)) -> Option<usize> {
        self.clock += 1;
        if let Some(i) = self.targets.iter().position(|t| t.size == size) {
            self.targets[i].used = self.clock;
            return Some(i);
        }
        if size.0 <= 0 || size.1 <= 0 {
            return None;
        }
        unsafe {
            if self.targets.len() >= MAX_TARGETS {
                let oldest = (0..self.targets.len()).min_by_key(|&i| self.targets[i].used)?;
                let t = self.targets.remove(oldest);
                delete(gl, &t.from);
                delete(gl, &t.to);
            }
            let from = target(gl, size)?;
            let Some(to) = target(gl, size) else {
                delete(gl, &from);
                return None;
            };
            self.targets.push(Targets {
                size,
                from,
                to,
                used: self.clock,
            });
        }
        Some(self.targets.len() - 1)
    }

    /// Frees the offscreen targets (after a fade, to give the memory back).
    ///
    /// # Safety
    /// A GL context must be current.
    pub(crate) unsafe fn release(&mut self, gl: &glow::Context) {
        for t in self.targets.drain(..) {
            unsafe {
                delete(gl, &t.from);
                delete(gl, &t.to);
            }
        }
    }

    /// # Safety
    /// A GL context must be current; `self` must not be used afterwards.
    pub(crate) unsafe fn destroy(&mut self, gl: &glow::Context) {
        unsafe {
            self.release(gl);
            gl.delete_program(self.program);
            gl.delete_vertex_array(self.vao);
        }
    }
}

/// # Safety
/// A GL context must be current.
unsafe fn target(gl: &glow::Context, (w, h): (i32, i32)) -> Option<Target> {
    unsafe {
        let texture = gl.create_texture().ok()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w,
            h,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
            (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
        let Ok(fbo) = gl.create_framebuffer() else {
            gl.delete_texture(texture);
            return None;
        };
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        let complete = gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        let t = Target { fbo, texture };
        if complete {
            Some(t)
        } else {
            log::error!("crossfade framebuffer is incomplete");
            delete(gl, &t);
            None
        }
    }
}

/// # Safety
/// A GL context must be current.
unsafe fn delete(gl: &glow::Context, t: &Target) {
    unsafe {
        gl.delete_framebuffer(t.fbo);
        gl.delete_texture(t.texture);
    }
}
