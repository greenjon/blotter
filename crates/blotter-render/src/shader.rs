//! Shaders are written in the GLSL ES 3.00 subset with no `#version` line.
//! [`link`] prepends the right header for the context, so one source runs on
//! desktop GL 3.3 core and on GLES 3.0. See docs/decisions.md.

use glow::HasContext;

use crate::GlFlavor;

pub const WARP_VERT: &str = r#"
layout(location = 0) in vec2 a_local; // position in the surface's unit square, after mesh bending
layout(location = 1) in vec2 a_uv;    // texture coordinate
uniform mat3 u_homography;            // unit square -> clip space, from the surface's corners
out vec2 v_uv;

void main() {
    v_uv = a_uv;
    vec3 p = u_homography * vec3(a_local, 1.0);
    // Passing w through gives perspective-correct interpolation of v_uv.
    gl_Position = vec4(p.xy, 0.0, p.z);
}
"#;

pub const WARP_FRAG: &str = r#"
in vec2 v_uv;
uniform mat3 u_input;   // texture space -> source image: the surface's input region
uniform sampler2D u_texture;
uniform sampler2D u_mask; // R: union of "show only" masks, G: product of inverted "hide" masks
uniform float u_opacity;
uniform float u_bgr;    // 1.0: texture bytes are B,G,R,A
uniform float u_opaque; // 1.0: fourth byte is padding, not alpha
uniform float u_multiply; // 1.0: multiply blend (see Renderer::set_blend)
uniform vec4 u_solid;     // used instead of the texture when u_use_solid is 1.0
uniform float u_use_solid;
uniform float u_grid;     // 1.0: draw the alignment grid instead of the texture
uniform vec4 u_adjust;    // brightness, contrast, saturation, gamma (see ColorAdjust)
uniform vec3 u_tint;
out vec4 o_color;

// Coverage of the alignment grid at `st`: 8x8 cells, a border and a circle,
// with lines about 1.5 output pixels wide whatever the surface's size.
float grid(vec2 st) {
    vec2 g = st * 8.0;
    vec2 to_line = abs(fract(g - 0.5) - 0.5) / max(fwidth(g), vec2(1e-6));
    float lines = 1.0 - clamp(min(to_line.x, to_line.y) - 0.75, 0.0, 1.0);
    vec2 to_edge = min(st, 1.0 - st) / max(fwidth(st), vec2(1e-6));
    float border = 1.0 - clamp(min(to_edge.x, to_edge.y) - 1.5, 0.0, 1.0);
    float r = length(st - 0.5);
    float circle = 1.0 - clamp(abs(r - 0.375) / max(fwidth(r), 1e-6) - 0.75, 0.0, 1.0);
    return max(max(lines, border), circle);
}

void main() {
    // Per pixel, so a perspective input region stays exact.
    vec3 s = u_input * vec3(v_uv, 1.0);
    vec2 st = s.xy / s.z;
    vec4 c = mix(texture(u_texture, st), u_solid, u_use_solid);
    if (u_grid > 0.5) {
        c = vec4(vec3(grid(st)), 1.0);
    }
    c.rgb = mix(c.rgb, c.bgr, u_bgr);
    c.a = mix(c.a, 1.0, u_opaque);

    // Colour correction; the defaults leave the colour unchanged.
    vec3 adj = (c.rgb - 0.5) * u_adjust.y + 0.5 + u_adjust.x;
    float luma = dot(adj, vec3(0.2126, 0.7152, 0.0722));
    adj = mix(vec3(luma), adj, u_adjust.z);
    adj = pow(clamp(adj, 0.0, 1.0), vec3(1.0 / u_adjust.w));
    c.rgb = adj * u_tint;

    vec2 m = texture(u_mask, v_uv).rg;
    float a = c.a * u_opacity * m.r * m.g;
    // Premultiplied colour for normal, add and screen. Multiply instead
    // outputs the factor the destination is multiplied by: white where the
    // surface is transparent.
    vec3 rgb = mix(c.rgb * a, mix(vec3(1.0), c.rgb, a), u_multiply);
    o_color = vec4(rgb, a);
}
"#;

fn header(flavor: GlFlavor) -> &'static str {
    match flavor {
        GlFlavor::Core33 => "#version 330 core\n",
        GlFlavor::Es30 => "#version 300 es\nprecision highp float;\n",
    }
}

/// Compiles and links a program.
///
/// # Safety
/// A GL context must be current.
pub unsafe fn link(
    gl: &glow::Context,
    flavor: GlFlavor,
    vert: &str,
    frag: &str,
) -> Result<glow::Program, String> {
    unsafe {
        let program = gl.create_program()?;
        let mut shaders = Vec::new();
        for (kind, src) in [(glow::VERTEX_SHADER, vert), (glow::FRAGMENT_SHADER, frag)] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{}{}", header(flavor), src));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let log = gl.get_shader_info_log(shader);
                gl.delete_shader(shader);
                for s in shaders {
                    gl.delete_shader(s);
                }
                gl.delete_program(program);
                return Err(format!("shader compile failed: {log}"));
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        for shader in shaders {
            gl.detach_shader(program, shader);
            gl.delete_shader(shader);
        }
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            gl.delete_program(program);
            return Err(format!("program link failed: {log}"));
        }
        Ok(program)
    }
}
