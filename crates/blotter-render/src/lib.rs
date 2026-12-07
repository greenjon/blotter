//! Draws a [`Project`]'s surfaces with OpenGL 3.3 core or OpenGL ES 3.0.
//!
//! Each surface is a unit square whose vertices go through the surface's
//! homography in the vertex shader. The shader outputs the homogeneous `w`
//! as `gl_Position.w`, so the GPU's perspective-correct interpolation makes
//! the warp exact with only two triangles per surface.

mod shader;
mod test_pattern;

use std::collections::{BTreeSet, HashMap};

use blotter_core::{Homography, Project, Source, Vec2};
use glow::HasContext;

/// Which GL variant the context is. Chooses the shader `#version` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlFlavor {
    /// Desktop OpenGL 3.3 core profile.
    Core33,
    /// OpenGL ES 3.0 (Android, Raspberry Pi, some ARM Linux drivers).
    Es30,
}

/// A rectangle in framebuffer pixels, origin bottom-left (GL convention).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// A video frame to upload: 4 bytes per pixel, tightly packed rows, top row first.
pub struct FrameRef<'a> {
    pub width: u32,
    pub height: u32,
    /// Bytes are B, G, R, A/X rather than R, G, B, A/X.
    pub bgr: bool,
    /// The fourth byte is padding, not alpha.
    pub opaque: bool,
    pub data: &'a [u8],
}

/// The key under which a live source's frames are stored, or `None` for
/// built-in sources.
pub fn source_key(source: &Source) -> Option<String> {
    match source {
        Source::TestPattern => None,
        Source::PipeWire { node } => Some(format!("pipewire:{node}")),
    }
}

struct SourceTexture {
    texture: glow::Texture,
    width: u32,
    height: u32,
    bgr: bool,
    opaque: bool,
}

pub struct Renderer {
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    test_pattern: glow::Texture,
    /// Shown on surfaces whose source has not delivered a frame.
    no_signal: glow::Texture,
    sources: HashMap<String, SourceTexture>,
    u_homography: Option<glow::UniformLocation>,
    u_opacity: Option<glow::UniformLocation>,
    u_texture: Option<glow::UniformLocation>,
    u_bgr: Option<glow::UniformLocation>,
    u_opaque: Option<glow::UniformLocation>,
}

impl Renderer {
    /// Creates GL resources. The context must be current.
    pub fn new(gl: &glow::Context, flavor: GlFlavor) -> Result<Self, String> {
        // SAFETY: plain GL calls on a current context; every object is created here
        // and deleted in `destroy`.
        unsafe {
            let program = shader::link(gl, flavor, shader::WARP_VERT, shader::WARP_FRAG)?;

            // Unit square as two triangles; each vertex is its own texture coordinate.
            let verts: [f32; 12] = [0., 0., 1., 0., 1., 1., 0., 0., 1., 1., 0., 1.];
            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&verts), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);

            let test_pattern = test_pattern::upload(gl)?;
            let no_signal = gl.create_texture()?;
            upload_rgba(gl, no_signal, 1, 1, &[28, 30, 40, 255]);

            Ok(Self {
                u_homography: gl.get_uniform_location(program, "u_homography"),
                u_opacity: gl.get_uniform_location(program, "u_opacity"),
                u_texture: gl.get_uniform_location(program, "u_texture"),
                u_bgr: gl.get_uniform_location(program, "u_bgr"),
                u_opaque: gl.get_uniform_location(program, "u_opaque"),
                program,
                vao,
                vbo,
                test_pattern,
                no_signal,
                sources: HashMap::new(),
            })
        }
    }

    /// Uploads a new frame for the live source `key` (see [`source_key`]).
    pub fn update_source(&mut self, gl: &glow::Context, key: &str, frame: FrameRef) {
        let expected = frame.width as usize * frame.height as usize * 4;
        if frame.data.len() != expected || frame.width == 0 || frame.height == 0 {
            log::warn!("ignoring malformed frame for {key}");
            return;
        }
        // SAFETY: GL calls on a current context; `data` holds width * height RGBA8 pixels.
        unsafe {
            let entry = match self.sources.get_mut(key) {
                Some(e) => e,
                None => {
                    let Ok(texture) = gl.create_texture() else {
                        return;
                    };
                    self.sources.entry(key.to_owned()).or_insert(SourceTexture {
                        texture,
                        width: 0,
                        height: 0,
                        bgr: false,
                        opaque: false,
                    })
                }
            };
            if (entry.width, entry.height) == (frame.width, frame.height) {
                gl.bind_texture(glow::TEXTURE_2D, Some(entry.texture));
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    frame.width as i32,
                    frame.height as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(frame.data)),
                );
                gl.bind_texture(glow::TEXTURE_2D, None);
            } else {
                upload_rgba(gl, entry.texture, frame.width, frame.height, frame.data);
                entry.width = frame.width;
                entry.height = frame.height;
            }
            entry.bgr = frame.bgr;
            entry.opaque = frame.opaque;
        }
    }

    /// Frees textures of live sources not in `keys`.
    pub fn retain_sources(&mut self, gl: &glow::Context, keys: &BTreeSet<String>) {
        self.sources.retain(|key, s| {
            let keep = keys.contains(key);
            if !keep {
                // SAFETY: deletes a texture this renderer created.
                unsafe { gl.delete_texture(s.texture) };
            }
            keep
        });
    }

    /// Clears `viewport` to black and draws every visible surface into it.
    ///
    /// Sets all the GL state it needs, so it can be interleaved with other
    /// renderers (such as egui's) on the same context.
    pub fn draw(&self, gl: &glow::Context, project: &Project, viewport: Viewport) {
        // SAFETY: GL calls on a current context using objects owned by `self`.
        unsafe {
            gl.viewport(viewport.x, viewport.y, viewport.width, viewport.height);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(viewport.x, viewport.y, viewport.width, viewport.height);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);

            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func_separate(
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );

            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(self.u_texture.as_ref(), 0);

            for surface in project.surfaces.iter().filter(|s| s.visible) {
                let Some(h) = Homography::unit_square_to_quad(surface.corners.map(to_ndc)) else {
                    continue; // Degenerate quad: nothing sensible to draw.
                };
                let (texture, bgr, opaque) = match source_key(&surface.source) {
                    None => (self.test_pattern, false, false),
                    Some(key) => match self.sources.get(&key) {
                        Some(s) => (s.texture, s.bgr, s.opaque),
                        None => (self.no_signal, false, false),
                    },
                };
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.uniform_1_f32(self.u_bgr.as_ref(), f32::from(u8::from(bgr)));
                gl.uniform_1_f32(self.u_opaque.as_ref(), f32::from(u8::from(opaque)));
                gl.uniform_matrix_3_f32_slice(self.u_homography.as_ref(), false, &h.0);
                gl.uniform_1_f32(self.u_opacity.as_ref(), surface.opacity);
                gl.draw_arrays(glow::TRIANGLES, 0, 6);
            }

            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.disable(glow::SCISSOR_TEST);
        }
    }

    /// Deletes GL resources. The context must be current.
    pub fn destroy(&self, gl: &glow::Context) {
        // SAFETY: deletes objects created in `new`; `self` is not used afterwards.
        unsafe {
            gl.delete_program(self.program);
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
            gl.delete_texture(self.test_pattern);
            gl.delete_texture(self.no_signal);
            for s in self.sources.values() {
                gl.delete_texture(s.texture);
            }
        }
    }
}

/// (Re)allocates `texture` as RGBA8 with linear filtering and fills it.
///
/// # Safety
/// A GL context must be current and `data` must hold `width * height` RGBA8 pixels.
unsafe fn upload_rgba(
    gl: &glow::Context,
    texture: glow::Texture,
    width: u32,
    height: u32,
    data: &[u8],
) {
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            width as i32,
            height as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(data)),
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
    }
}

/// Normalized output coordinates (origin top-left, y down) to GL clip space.
fn to_ndc(p: Vec2) -> Vec2 {
    Vec2::new(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0)
}

fn as_bytes(data: &[f32]) -> &[u8] {
    // SAFETY: f32 has no padding and any byte pattern is a valid u8.
    unsafe { std::slice::from_raw_parts(data.as_ptr().cast(), std::mem::size_of_val(data)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndc_corners() {
        assert_eq!(to_ndc(Vec2::new(0.0, 0.0)), Vec2::new(-1.0, 1.0));
        assert_eq!(to_ndc(Vec2::new(1.0, 1.0)), Vec2::new(1.0, -1.0));
    }
}
