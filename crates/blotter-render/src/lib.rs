//! Draws a [`Project`]'s surfaces with OpenGL 3.3 core or OpenGL ES 3.0.
//!
//! Each surface is a unit square whose vertices go through the surface's
//! homography in the vertex shader. The shader outputs the homogeneous `w`
//! as `gl_Position.w`, so the GPU's perspective-correct interpolation makes
//! the warp exact with only two triangles per surface.

mod shader;
mod test_pattern;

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

pub struct Renderer {
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    test_pattern: glow::Texture,
    u_homography: Option<glow::UniformLocation>,
    u_opacity: Option<glow::UniformLocation>,
    u_texture: Option<glow::UniformLocation>,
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

            Ok(Self {
                u_homography: gl.get_uniform_location(program, "u_homography"),
                u_opacity: gl.get_uniform_location(program, "u_opacity"),
                u_texture: gl.get_uniform_location(program, "u_texture"),
                program,
                vao,
                vbo,
                test_pattern,
            })
        }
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
                let texture = match surface.source {
                    Source::TestPattern => self.test_pattern,
                };
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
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
        }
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
