//! YUV to RGB for Android's decoded and captured images.

use ndk::media::image_reader::Image;

use crate::{PixelFormat, VideoFrame};

/// Converts a YUV 4:2:0 image to RGB, limited range, BT.709 or BT.601.
pub(crate) fn to_rgb(image: &Image, hd: bool) -> Option<VideoFrame> {
    let crop = image.crop_rect().ok()?;
    let (left, top) = (crop.left.max(0) as usize, crop.top.max(0) as usize);
    let width = (crop.right - crop.left).max(0) as usize;
    let height = (crop.bottom - crop.top).max(0) as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let y = image.plane_data(0).ok()?;
    let u = image.plane_data(1).ok()?;
    let v = image.plane_data(2).ok()?;
    let y_row = image.plane_row_stride(0).ok()? as usize;
    let y_px = image.plane_pixel_stride(0).ok()? as usize;
    let c_row = image.plane_row_stride(1).ok()? as usize;
    let c_px = image.plane_pixel_stride(1).ok()? as usize;
    // Fixed point, times 256: (Cr→R, Cb→G, Cr→G, Cb→B).
    let (rv, gu, gv, bu) = if hd {
        (459, 55, 136, 541)
    } else {
        (409, 100, 208, 516)
    };
    let mut data = vec![0u8; width * height * 4];
    for (row, out) in data.chunks_exact_mut(width * 4).enumerate() {
        let (yy, cy) = (top + row, (top + row) / 2);
        for (col, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (yx, cx) = (left + col, (left + col) / 2);
            let luma = i32::from(*y.get(yy * y_row + yx * y_px).unwrap_or(&16));
            let ci = cy * c_row + cx * c_px;
            let cb = i32::from(*u.get(ci).unwrap_or(&128)) - 128;
            let cr = i32::from(*v.get(ci).unwrap_or(&128)) - 128;
            let c = 298 * (luma - 16) + 128;
            px[0] = ((c + rv * cr) >> 8).clamp(0, 255) as u8;
            px[1] = ((c - gu * cb - gv * cr) >> 8).clamp(0, 255) as u8;
            px[2] = ((c + bu * cb) >> 8).clamp(0, 255) as u8;
            px[3] = 255;
        }
    }
    Some(VideoFrame {
        width: width as u32,
        height: height as u32,
        format: PixelFormat::Rgbx,
        data,
    })
}
