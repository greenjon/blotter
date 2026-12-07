//! Mask textures: each masked surface gets an RG8 texture in its texture
//! space. R is the union of its "show only" masks (1 everywhere if it has
//! none), G is the product of its inverted "hide" masks. The surface shader
//! multiplies alpha by R * G.
//!
//! A mask is drawn as: stencil-fill the polygon (even-odd, so any outline
//! works), blur by its feather (separable Gaussian), then blend into the
//! surface's texture. This happens only when the surface's masks change.

use std::collections::HashMap;

use blotter_core::{Mask, MaskMode, Project, SurfaceId};
use glow::HasContext;

use crate::{GlFlavor, as_bytes, shader};

/// Mask texture resolution in texels per side.
const SIZE: i32 = 1024;
/// Most blur taps on each side of the centre; wide feathers space them out.
const MAX_TAPS: i32 = 24;

const FILL_VERT: &str = r#"
layout(location = 0) in vec2 a_pos; // 0..1 texture space
out vec2 v_uv;
void main() {
    v_uv = a_pos;
    gl_Position = vec4(a_pos * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const FILL_FRAG: &str = r#"
out vec4 o_color;
void main() {
    o_color = vec4(1.0);
}
"#;

/// Blurs along `u_step` with `u_taps` samples each side; with 0 taps, copies.
/// Writes the result to every channel so colour masks can pick one.
const BLUR_FRAG: &str = r#"
in vec2 v_uv;
uniform sampler2D u_texture;
uniform vec2 u_step;  // texture-space distance between taps
uniform int u_taps;
uniform float u_sigma; // in taps
out vec4 o_color;
void main() {
    float sum = texture(u_texture, v_uv).r;
    float weight = 1.0;
    for (int i = 1; i <= u_taps; i++) {
        float w = exp(-float(i * i) / (2.0 * u_sigma * u_sigma));
        sum += w * (texture(u_texture, v_uv + u_step * float(i)).r
                  + texture(u_texture, v_uv - u_step * float(i)).r);
        weight += 2.0 * w;
    }
    o_color = vec4(sum / weight);
}
"#;

struct SurfaceMask {
    /// The masks this texture was drawn from, to detect changes.
    masks: Vec<Mask>,
    texture: glow::Texture,
}

pub(crate) struct MaskRenderer {
    fill: glow::Program,
    blur: glow::Program,
    u_step: Option<glow::UniformLocation>,
    u_taps: Option<glow::UniformLocation>,
    u_sigma: Option<glow::UniformLocation>,
    u_texture: Option<glow::UniformLocation>,
    quad_vao: glow::VertexArray,
    quad_vbo: glow::Buffer,
    poly_vao: glow::VertexArray,
    poly_vbo: glow::Buffer,
    fbo: glow::Framebuffer,
    stencil: glow::Renderbuffer,
    scratch: [glow::Texture; 2],
    /// Used for surfaces without masks: R = G = 1.
    white: glow::Texture,
    surfaces: HashMap<SurfaceId, SurfaceMask>,
}

impl MaskRenderer {
    /// # Safety
    /// A GL context must be current.
    pub(crate) unsafe fn new(gl: &glow::Context, flavor: GlFlavor) -> Result<Self, String> {
        unsafe {
            let fill = shader::link(gl, flavor, FILL_VERT, FILL_FRAG)?;
            let blur = shader::link(gl, flavor, FILL_VERT, BLUR_FRAG)?;

            let quad: [f32; 12] = [0., 0., 1., 0., 1., 1., 0., 0., 1., 1., 0., 1.];
            let (quad_vao, quad_vbo) = vertex_array(gl)?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad_vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&quad), glow::STATIC_DRAW);
            let (poly_vao, poly_vbo) = vertex_array(gl)?;
            gl.bind_buffer(glow::ARRAY_BUFFER, None);

            let scratch = [
                texture(gl, glow::R8, glow::RED, SIZE)?,
                texture(gl, glow::R8, glow::RED, SIZE)?,
            ];
            let white = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(white));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                1,
                1,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&[255, 255, 255, 255])),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);

            let stencil = gl.create_renderbuffer()?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(stencil));
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::DEPTH24_STENCIL8, SIZE, SIZE);
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);

            let fbo = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_STENCIL_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(stencil),
            );
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(scratch[0]),
                0,
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                return Err(format!("mask framebuffer incomplete (status {status:#x})"));
            }

            Ok(Self {
                u_step: gl.get_uniform_location(blur, "u_step"),
                u_taps: gl.get_uniform_location(blur, "u_taps"),
                u_sigma: gl.get_uniform_location(blur, "u_sigma"),
                u_texture: gl.get_uniform_location(blur, "u_texture"),
                fill,
                blur,
                quad_vao,
                quad_vbo,
                poly_vao,
                poly_vbo,
                fbo,
                stencil,
                scratch,
                white,
                surfaces: HashMap::new(),
            })
        }
    }

    /// The mask texture to multiply a surface by.
    /// A 1×1 white mask: shows everything.
    pub(crate) fn white(&self) -> glow::Texture {
        self.white
    }

    pub(crate) fn texture(&self, id: SurfaceId) -> glow::Texture {
        self.surfaces.get(&id).map_or(self.white, |m| m.texture)
    }

    /// Redraws mask textures whose masks changed and frees unused ones.
    /// Leaves the default framebuffer bound; changes viewport, blend,
    /// stencil and colour-mask state.
    pub(crate) fn sync(&mut self, gl: &glow::Context, project: &Project) {
        // SAFETY: GL calls on a current context, on objects owned by `self`.
        unsafe {
            self.surfaces.retain(|id, m| {
                let keep = project.surface(*id).is_some_and(|s| !s.masks.is_empty());
                if !keep {
                    gl.delete_texture(m.texture);
                }
                keep
            });
            let mut dirty = false;
            for surface in project.surfaces.iter().filter(|s| !s.masks.is_empty()) {
                if self
                    .surfaces
                    .get(&surface.id)
                    .is_some_and(|m| m.masks == surface.masks)
                {
                    continue;
                }
                let texture = match self.surfaces.get(&surface.id) {
                    Some(m) => m.texture,
                    None => match texture(gl, glow::RG8, glow::RG, SIZE) {
                        Ok(t) => t,
                        Err(e) => {
                            log::error!("could not create mask texture: {e}");
                            continue;
                        }
                    },
                };
                if !dirty {
                    self.begin(gl);
                    dirty = true;
                }
                self.draw_surface(gl, texture, &surface.masks);
                self.surfaces.insert(
                    surface.id,
                    SurfaceMask {
                        masks: surface.masks.clone(),
                        texture,
                    },
                );
            }
            if dirty {
                self.end(gl);
            }
        }
    }

    unsafe fn begin(&self, gl: &glow::Context) {
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.viewport(0, 0, SIZE, SIZE);
            // egui leaves scissoring on; it would clip these passes.
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.active_texture(glow::TEXTURE0);
        }
    }

    unsafe fn end(&self, gl: &glow::Context) {
        unsafe {
            gl.color_mask(true, true, true, true);
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
        }
    }

    unsafe fn draw_surface(&self, gl: &glow::Context, target: glow::Texture, masks: &[Mask]) {
        unsafe {
            let any_show_only = masks.iter().any(|m| m.mode == MaskMode::ShowOnly);
            self.attach(gl, target);
            gl.color_mask(true, true, true, true);
            gl.disable(glow::BLEND);
            gl.clear_color(if any_show_only { 0.0 } else { 1.0 }, 1.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);

            for mask in masks {
                self.fill_polygon(gl, mask);
                // Even with no feather, blur by a texel to smooth jagged edges.
                let radius = (mask.feather() * SIZE as f32).max(1.0);
                self.blur_pass(gl, self.scratch[0], self.scratch[1], [1.0, 0.0], radius);
                self.blur_pass(gl, self.scratch[1], self.scratch[0], [0.0, 1.0], radius);

                // Blend the blurred mask into its channel of the target.
                self.attach(gl, target);
                gl.enable(glow::BLEND);
                match mask.mode {
                    MaskMode::ShowOnly => {
                        gl.color_mask(true, false, false, false);
                        gl.blend_equation(glow::MAX);
                    }
                    MaskMode::Hide => {
                        gl.color_mask(false, true, false, false);
                        gl.blend_equation(glow::FUNC_ADD);
                        gl.blend_func(glow::ZERO, glow::ONE_MINUS_SRC_COLOR);
                    }
                }
                self.run_blur(gl, self.scratch[0], [0.0, 0.0], 0, 1.0);
                gl.disable(glow::BLEND);
                gl.color_mask(true, true, true, true);
            }
        }
    }

    /// Fills `scratch[0]` with 1 inside the polygon (even-odd rule), 0 outside.
    unsafe fn fill_polygon(&self, gl: &glow::Context, mask: &Mask) {
        let verts: Vec<f32> = mask.points().iter().flat_map(|p| [p.x, p.y]).collect();
        unsafe {
            self.attach(gl, self.scratch[0]);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear_stencil(0);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::STENCIL_BUFFER_BIT);
            gl.use_program(Some(self.fill));

            // Every triangle of a fan from point 0 flips the stencil under it:
            // pixels covered an odd number of times are inside.
            gl.enable(glow::STENCIL_TEST);
            gl.color_mask(false, false, false, false);
            gl.stencil_func(glow::ALWAYS, 0, 0xff);
            gl.stencil_op(glow::KEEP, glow::KEEP, glow::INVERT);
            gl.bind_vertex_array(Some(self.poly_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.poly_vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&verts), glow::STREAM_DRAW);
            gl.draw_arrays(glow::TRIANGLE_FAN, 0, mask.points().len() as i32);

            gl.color_mask(true, true, true, true);
            gl.stencil_func(glow::NOTEQUAL, 0, 0xff);
            gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
            gl.bind_vertex_array(Some(self.quad_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
            gl.disable(glow::STENCIL_TEST);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
        }
    }

    /// One direction of a Gaussian blur of `radius` texels from `src` into `dst`.
    unsafe fn blur_pass(
        &self,
        gl: &glow::Context,
        src: glow::Texture,
        dst: glow::Texture,
        dir: [f32; 2],
        radius: f32,
    ) {
        let taps = (radius.ceil() as i32).clamp(1, MAX_TAPS);
        let spacing = radius / taps as f32 / SIZE as f32;
        unsafe {
            self.attach(gl, dst);
            self.run_blur(
                gl,
                src,
                [dir[0] * spacing, dir[1] * spacing],
                taps,
                taps as f32 / 2.0,
            );
        }
    }

    unsafe fn run_blur(
        &self,
        gl: &glow::Context,
        src: glow::Texture,
        step: [f32; 2],
        taps: i32,
        sigma: f32,
    ) {
        unsafe {
            gl.use_program(Some(self.blur));
            gl.bind_texture(glow::TEXTURE_2D, Some(src));
            gl.uniform_1_i32(self.u_texture.as_ref(), 0);
            gl.uniform_2_f32(self.u_step.as_ref(), step[0], step[1]);
            gl.uniform_1_i32(self.u_taps.as_ref(), taps);
            gl.uniform_1_f32(self.u_sigma.as_ref(), sigma);
            gl.bind_vertex_array(Some(self.quad_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }

    unsafe fn attach(&self, gl: &glow::Context, texture: glow::Texture) {
        unsafe {
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
        }
    }

    /// # Safety
    /// A GL context must be current; `self` must not be used afterwards.
    pub(crate) unsafe fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.fill);
            gl.delete_program(self.blur);
            gl.delete_vertex_array(self.quad_vao);
            gl.delete_buffer(self.quad_vbo);
            gl.delete_vertex_array(self.poly_vao);
            gl.delete_buffer(self.poly_vbo);
            gl.delete_framebuffer(self.fbo);
            gl.delete_renderbuffer(self.stencil);
            for t in self.scratch.iter().chain([&self.white]) {
                gl.delete_texture(*t);
            }
            for m in self.surfaces.values() {
                gl.delete_texture(m.texture);
            }
        }
    }
}

/// A VAO whose attribute 0 reads vec2s from a new buffer.
unsafe fn vertex_array(gl: &glow::Context) -> Result<(glow::VertexArray, glow::Buffer), String> {
    unsafe {
        let vao = gl.create_vertex_array()?;
        let vbo = gl.create_buffer()?;
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
        gl.bind_vertex_array(None);
        Ok((vao, vbo))
    }
}

/// An empty, linearly filtered, edge-clamped texture.
unsafe fn texture(
    gl: &glow::Context,
    internal: u32,
    format: u32,
    size: i32,
) -> Result<glow::Texture, String> {
    unsafe {
        let t = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            internal as i32,
            size,
            size,
            0,
            format,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
        Ok(t)
    }
}
