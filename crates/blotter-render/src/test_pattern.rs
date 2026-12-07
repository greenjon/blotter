//! The built-in calibration pattern: a checkerboard with a grid, a circle
//! (to judge aspect ratio and warp), and a coloured marker in each corner
//! (to judge orientation): top-left red, top-right green, bottom-right blue,
//! bottom-left yellow.

use glow::HasContext;

pub const SIZE: usize = 512;
const CELL: usize = 64;
const MARKER: usize = 48;

/// RGBA8 pixels, first row at the top (texture coordinate v = 0).
pub fn pixels() -> Vec<u8> {
    let mut px = Vec::with_capacity(SIZE * SIZE * 4);
    let centre = SIZE as f32 / 2.0;
    let radius = SIZE as f32 * 0.4;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut c: [u8; 3] = if ((x / CELL) + (y / CELL)).is_multiple_of(2) {
                [40; 3]
            } else {
                [90; 3]
            };

            let on_grid = x % CELL < 2 || y % CELL < 2 || x >= SIZE - 2 || y >= SIZE - 2;
            let d = ((x as f32 + 0.5 - centre).hypot(y as f32 + 0.5 - centre) - radius).abs();
            let on_cross =
                (x as f32 + 0.5 - centre).abs() < 1.5 || (y as f32 + 0.5 - centre).abs() < 1.5;
            if on_grid || d < 1.5 || on_cross {
                c = [230; 3];
            }

            let left = x < MARKER;
            let right = x >= SIZE - MARKER;
            let top = y < MARKER;
            let bottom = y >= SIZE - MARKER;
            match (top, bottom, left, right) {
                (true, _, true, _) => c = [220, 40, 40],
                (true, _, _, true) => c = [40, 200, 60],
                (_, true, _, true) => c = [50, 90, 230],
                (_, true, true, _) => c = [230, 210, 40],
                _ => {}
            }
            px.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    px
}

/// # Safety
/// A GL context must be current.
pub unsafe fn upload(gl: &glow::Context) -> Result<glow::Texture, String> {
    let data = pixels();
    unsafe {
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            SIZE as i32,
            SIZE as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(&data)),
        );
        gl.generate_mipmap(glow::TEXTURE_2D);
        let params = [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ];
        for (name, value) in params {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
        Ok(tex)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(px: &[u8], x: usize, y: usize) -> [u8; 3] {
        let i = (y * SIZE + x) * 4;
        [px[i], px[i + 1], px[i + 2]]
    }

    #[test]
    fn corner_markers() {
        let px = pixels();
        assert_eq!(px.len(), SIZE * SIZE * 4);
        let far = SIZE - 10;
        assert_eq!(at(&px, 10, 10), [220, 40, 40]);
        assert_eq!(at(&px, far, 10), [40, 200, 60]);
        assert_eq!(at(&px, far, far), [50, 90, 230]);
        assert_eq!(at(&px, 10, far), [230, 210, 40]);
    }
}
