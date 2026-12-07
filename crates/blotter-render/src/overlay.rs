//! Editing overlays drawn on the output: outlines of surfaces, so the
//! mapping can be lined up with the real objects from the projector's side.
//!
//! Lines are built as triangles on the CPU: wide `GL_LINES` are not
//! available in core profiles, and there are only a few hundred vertices.

use blotter_core::Vec2;
use glow::HasContext;

use crate::shader;
use crate::{GlFlavor, Viewport, as_bytes};

/// A closed polyline in normalised output coordinates.
pub struct Outline {
    pub points: Vec<Vec2>,
    /// Straight RGBA.
    pub color: [f32; 4],
    /// Width in output pixels.
    pub width: f32,
}

const VERT: &str = r#"
layout(location = 0) in vec2 a_pos; // clip space
void main() {
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

const FRAG: &str = r#"
uniform vec4 u_color;
out vec4 o_color;
void main() {
    o_color = u_color;
}
"#;

pub(crate) struct OverlayRenderer {
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    u_color: Option<glow::UniformLocation>,
}

impl OverlayRenderer {
    /// # Safety
    /// A GL context must be current.
    pub(crate) unsafe fn new(gl: &glow::Context, flavor: GlFlavor) -> Result<Self, String> {
        unsafe {
            let program = shader::link(gl, flavor, VERT, FRAG)?;
            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            Ok(Self {
                u_color: gl.get_uniform_location(program, "u_color"),
                program,
                vao,
                vbo,
            })
        }
    }

    /// Draws `outlines` over whatever is in `viewport`.
    ///
    /// # Safety
    /// A GL context must be current.
    pub(crate) unsafe fn draw(&self, gl: &glow::Context, outlines: &[Outline], viewport: Viewport) {
        let size = [viewport.width as f32, viewport.height as f32];
        unsafe {
            gl.viewport(viewport.x, viewport.y, viewport.width, viewport.height);
            gl.disable(glow::SCISSOR_TEST);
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
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            for outline in outlines {
                let vertices = thick_loop(&outline.points, outline.width, size);
                if vertices.is_empty() {
                    continue;
                }
                let [r, g, b, a] = outline.color;
                gl.uniform_4_f32(self.u_color.as_ref(), r, g, b, a);
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&vertices), glow::STREAM_DRAW);
                gl.draw_arrays(glow::TRIANGLES, 0, (vertices.len() / 2) as i32);
            }
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.use_program(None);
        }
    }

    /// Covers `viewport` with a colour (straight RGBA), blended over what is
    /// there.
    ///
    /// # Safety
    /// A GL context must be current.
    pub(crate) unsafe fn fill(&self, gl: &glow::Context, viewport: Viewport, color: [f32; 4]) {
        let square: [f32; 12] = [
            -1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, 1.0,
        ];
        unsafe {
            gl.viewport(viewport.x, viewport.y, viewport.width, viewport.height);
            gl.disable(glow::SCISSOR_TEST);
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
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            let [r, g, b, a] = color;
            gl.uniform_4_f32(self.u_color.as_ref(), r, g, b, a);
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&square), glow::STREAM_DRAW);
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.use_program(None);
        }
    }

    /// # Safety
    /// A GL context must be current; `self` must not be used afterwards.
    pub(crate) unsafe fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
        }
    }
}

/// Triangles (clip-space x, y pairs) for a closed polyline `width` pixels
/// wide, with a square at each vertex to fill the joins.
fn thick_loop(points: &[Vec2], width: f32, size: [f32; 2]) -> Vec<f32> {
    let px = |p: Vec2| [p.x * size[0], p.y * size[1]];
    let clip = |[x, y]: [f32; 2]| [x / size[0] * 2.0 - 1.0, 1.0 - y / size[1] * 2.0];
    let half = width * 0.5;
    let mut out = Vec::new();
    let mut quad = |a: [f32; 2], b: [f32; 2], c: [f32; 2], d: [f32; 2]| {
        for p in [a, b, c, a, c, d] {
            out.extend(clip(p));
        }
    };
    if points.len() < 2 {
        return Vec::new();
    }
    for (i, &p) in points.iter().enumerate() {
        let [ax, ay] = px(p);
        let [bx, by] = px(points[(i + 1) % points.len()]);
        let (dx, dy) = (bx - ax, by - ay);
        let len = (dx * dx + dy * dy).sqrt();
        if len > 1e-3 {
            let (nx, ny) = (-dy / len * half, dx / len * half);
            quad(
                [ax + nx, ay + ny],
                [bx + nx, by + ny],
                [bx - nx, by - ny],
                [ax - nx, ay - ny],
            );
        }
        quad(
            [ax - half, ay - half],
            [ax + half, ay - half],
            [ax + half, ay + half],
            [ax - half, ay + half],
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thick_loop_covers_each_edge_and_join() {
        let square = [
            Vec2::new(0.25, 0.25),
            Vec2::new(0.75, 0.25),
            Vec2::new(0.75, 0.75),
            Vec2::new(0.25, 0.75),
        ];
        let v = thick_loop(&square, 4.0, [100.0, 100.0]);
        // 4 edges + 4 joins, 6 vertices each, 2 floats per vertex.
        assert_eq!(v.len(), 8 * 6 * 2);
        assert!(v.iter().all(|c| (-1.0..=1.0).contains(c)));
    }
}
