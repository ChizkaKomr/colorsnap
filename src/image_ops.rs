use anyhow::{Context, Result};
use std::io::BufWriter;

/// Pixel format of captured Wayland SHM buffers, normalized to RGBA8888 internally
/// or kept in native ARGB8888/XRGB8888 for zero-copy blitting onto Wayland surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Argb8888,
    Xrgb8888,
    Abgr8888,
    Xbgr8888,
}

impl PixelFormat {
    /// Convert a 4-byte pixel from this format to `[R, G, B, A]`.
    #[inline(always)]
    pub fn to_rgba(self, px: [u8; 4]) -> [u8; 4] {
        // Note: On little-endian x86_64/aarch64, Wayland WL_SHM_FORMAT_ARGB8888 is [B, G, R, A] in memory.
        match self {
            PixelFormat::Argb8888 => [px[2], px[1], px[0], px[3]],
            PixelFormat::Xrgb8888 => [px[2], px[1], px[0], 255],
            PixelFormat::Abgr8888 => [px[0], px[1], px[2], px[3]],
            PixelFormat::Xbgr8888 => [px[0], px[1], px[2], 255],
        }
    }

    /// Convert `[R, G, B, A]` back to a 4-byte pixel in this format.
    #[inline(always)]
    pub fn from_rgba(self, rgba: [u8; 4]) -> [u8; 4] {
        match self {
            PixelFormat::Argb8888 => [rgba[2], rgba[1], rgba[0], rgba[3]],
            PixelFormat::Xrgb8888 => [rgba[2], rgba[1], rgba[0], 255],
            PixelFormat::Abgr8888 => [rgba[0], rgba[1], rgba[2], rgba[3]],
            PixelFormat::Xbgr8888 => [rgba[0], rgba[1], rgba[2], 255],
        }
    }
}

/// Captured image for a single output, storing both original color and precomputed
/// black-and-white (grayscale) buffers in the same native Wayland SHM format for fast compositing.
pub struct CapturedOutput {
    pub name: String,
    /// Logical position and size in global compositor coordinates.
    pub logical_x: i32,
    pub logical_y: i32,
    pub logical_width: i32,
    pub logical_height: i32,
    /// Physical buffer dimensions in pixels.
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    /// Original color pixels (native SHM format).
    pub color_bytes: Vec<u8>,
    /// Precomputed grayscale pixels (native SHM format).
    pub gray_bytes: Vec<u8>,
}

impl CapturedOutput {
    /// Build a `CapturedOutput` from raw captured buffer bytes, precomputing the grayscale buffer.
    pub fn new(
        name: String,
        logical_x: i32,
        logical_y: i32,
        logical_width: i32,
        logical_height: i32,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        color_bytes: Vec<u8>,
        y_invert: bool,
        blur_radius: usize,
    ) -> Self {
        let mut color_bytes = color_bytes;
        if y_invert {
            flip_vertical(&mut color_bytes, height as usize, stride as usize);
        }

        let mut gray_bytes = to_grayscale(&color_bytes, width, height, stride, format);
        if blur_radius > 0 {
            blur_grayscale(&mut gray_bytes, width, height, stride, format, blur_radius);
        }

        Self {
            name,
            logical_x,
            logical_y,
            logical_width,
            logical_height,
            width,
            height,
            stride,
            format,
            color_bytes,
            gray_bytes,
        }
    }

    /// Logical-to-physical scale factor along X.
    pub fn scale_x(&self) -> f64 {
        if self.logical_width > 0 {
            self.width as f64 / self.logical_width as f64
        } else {
            1.0
        }
    }

    /// Logical-to-physical scale factor along Y.
    pub fn scale_y(&self) -> f64 {
        if self.logical_height > 0 {
            self.height as f64 / self.logical_height as f64
        } else {
            1.0
        }
    }
}

fn flip_vertical(buf: &mut [u8], height: usize, stride: usize) {
    if height <= 1 {
        return;
    }
    for row in 0..(height / 2) {
        let top_start = row * stride;
        let bot_start = (height - 1 - row) * stride;
        let (top, bot) = buf.split_at_mut(bot_start);
        top[top_start..top_start + stride].swap_with_slice(&mut bot[..stride]);
    }
}

/// Convert a native SHM pixel buffer to grayscale (black & white) using Rec.709 luminance.
pub fn to_grayscale(
    src: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    format: PixelFormat,
) -> Vec<u8> {
    let mut dst = vec![0u8; src.len()];
    let w = width as usize;
    let h = height as usize;
    let s = stride as usize;

    for y in 0..h {
        let row_off = y * s;
        for x in 0..w {
            let off = row_off + x * 4;
            let px = [src[off], src[off + 1], src[off + 2], src[off + 3]];
            let [r, g, b, a] = format.to_rgba(px);
            // Rec.709 luma: (54*R + 183*G + 19*B) / 256
            let luma = ((54u32 * r as u32 + 183u32 * g as u32 + 19u32 * b as u32) >> 8) as u8;
            // Slightly dim unselected area (90%) for extra visual contrast with the colored selection
            let dim_luma = ((luma as u32 * 230) >> 8) as u8;
            let out_px = format.from_rgba([dim_luma, dim_luma, dim_luma, a]);
            dst[off..off + 4].copy_from_slice(&out_px);
        }
    }

    dst
}

/// Fast 3-pass separable sliding-window box blur on the 1-channel luminance of `gray_bytes`,
/// approximating a smooth Gaussian blur in O(W * H) time.
pub fn blur_grayscale(
    gray: &mut [u8],
    width: u32,
    height: u32,
    stride: u32,
    format: PixelFormat,
    radius: usize,
) {
    let w = width as usize;
    let h = height as usize;
    let s = stride as usize;
    if w == 0 || h == 0 || radius == 0 {
        return;
    }

    let mut buf_a = vec![0u8; w * h];
    let mut buf_b = vec![0u8; w * h];

    // Extract single luminance channel
    for y in 0..h {
        let row_off = y * s;
        let dst_off = y * w;
        for x in 0..w {
            let off = row_off + x * 4;
            let px = [gray[off], gray[off + 1], gray[off + 2], gray[off + 3]];
            buf_a[dst_off + x] = format.to_rgba(px)[0];
        }
    }

    let win = (radius * 2 + 1) as u32;
    let r = radius as isize;
    let wi = w as isize;
    let hi = h as isize;

    for _ in 0..3 {
        // Horizontal pass: buf_a -> buf_b
        for y in 0..h {
            let row = &buf_a[y * w..(y + 1) * w];
            let out = &mut buf_b[y * w..(y + 1) * w];
            let mut sum: u32 = 0;
            for dx in -r..=r {
                let sx = dx.clamp(0, wi - 1) as usize;
                sum += row[sx] as u32;
            }
            for x in 0..w {
                out[x] = (sum / win) as u8;
                let add_x = (x as isize + r + 1).clamp(0, wi - 1) as usize;
                let sub_x = (x as isize - r).clamp(0, wi - 1) as usize;
                sum = sum + row[add_x] as u32 - row[sub_x] as u32;
            }
        }

        // Vertical pass: buf_b -> buf_a
        for x in 0..w {
            let mut sum: u32 = 0;
            for dy in -r..=r {
                let sy = dy.clamp(0, hi - 1) as usize;
                sum += buf_b[sy * w + x] as u32;
            }
            for y in 0..h {
                buf_a[y * w + x] = (sum / win) as u8;
                let add_y = (y as isize + r + 1).clamp(0, hi - 1) as usize;
                let sub_y = (y as isize - r).clamp(0, hi - 1) as usize;
                sum = sum + buf_b[add_y * w + x] as u32 - buf_b[sub_y * w + x] as u32;
            }
        }
    }

    // Write blurred luminance back into native SHM buffer
    for y in 0..h {
        let row_off = y * s;
        let src_off = y * w;
        for x in 0..w {
            let off = row_off + x * 4;
            let l = buf_a[src_off + x];
            let out_px = format.from_rgba([l, l, l, 255]);
            gray[off..off + 4].copy_from_slice(&out_px);
        }
    }
}

/// Logical rectangle in global compositor coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl LogicalRect {
    pub fn from_points(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        let min_x = x1.min(x2).floor() as i32;
        let min_y = y1.min(y2).floor() as i32;
        let max_x = x1.max(x2).ceil() as i32;
        let max_y = y1.max(y2).ceil() as i32;
        Self {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0),
            height: (max_y - min_y).max(0),
        }
    }
}

/// Crop the selected `LogicalRect` from the captured outputs and encode as PNG bytes.
/// Supports selections on a single output or spanning multiple outputs.
pub fn crop_and_encode_png(outputs: &[CapturedOutput], rect: LogicalRect) -> Result<Vec<u8>> {
    anyhow::ensure!(rect.width > 0 && rect.height > 0, "Selection area is empty");

    // Determine the output scale: use the max scale of intersecting outputs so high-DPI
    // monitors preserve full native resolution.
    let mut target_scale = 1.0_f64;
    for out in outputs {
        let ox2 = out.logical_x + out.logical_width;
        let oy2 = out.logical_y + out.logical_height;
        let rx2 = rect.x + rect.width;
        let ry2 = rect.y + rect.height;
        if rect.x < ox2 && rx2 > out.logical_x && rect.y < oy2 && ry2 > out.logical_y {
            target_scale = target_scale.max(out.scale_x()).max(out.scale_y());
        }
    }

    let out_w = ((rect.width as f64) * target_scale).round().max(1.0) as u32;
    let out_h = ((rect.height as f64) * target_scale).round().max(1.0) as u32;
    let mut rgba_buf = vec![0u8; (out_w * out_h * 4) as usize];

    for py in 0..out_h {
        let gy = rect.y as f64 + (py as f64 + 0.5) / target_scale;
        for px in 0..out_w {
            let gx = rect.x as f64 + (px as f64 + 0.5) / target_scale;

            // Find output containing (gx, gy)
            for out in outputs {
                let lx = gx - out.logical_x as f64;
                let ly = gy - out.logical_y as f64;
                if lx >= 0.0
                    && ly >= 0.0
                    && lx < out.logical_width as f64
                    && ly < out.logical_height as f64
                {
                    let sx = ((lx * out.scale_x()).floor() as u32).min(out.width - 1);
                    let sy = ((ly * out.scale_y()).floor() as u32).min(out.height - 1);
                    let src_off = (sy * out.stride + sx * 4) as usize;
                    let src_px = [
                        out.color_bytes[src_off],
                        out.color_bytes[src_off + 1],
                        out.color_bytes[src_off + 2],
                        out.color_bytes[src_off + 3],
                    ];
                    let rgba = out.format.to_rgba(src_px);
                    let dst_off = ((py * out_w + px) * 4) as usize;
                    rgba_buf[dst_off..dst_off + 4].copy_from_slice(&rgba);
                    break;
                }
            }
        }
    }

    let mut png_data = Vec::new();
    {
        let writer = BufWriter::new(&mut png_data);
        let mut encoder = png::Encoder::new(writer, out_w, out_h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut png_writer = encoder
            .write_header()
            .context("Failed to write PNG header")?;
        png_writer
            .write_image_data(&rgba_buf)
            .context("Failed to encode PNG image data")?;
    }

    Ok(png_data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_grayscale_and_crop_png() {
        // 4x4 red/blue image in XRGB8888 (memory: [B, G, R, X])
        let mut color = vec![0u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 0..4 {
                let off = (y * 4 + x) * 4;
                if x < 2 {
                    // Red: B=0, G=0, R=255, X=255
                    color[off..off + 4].copy_from_slice(&[0, 0, 255, 255]);
                } else {
                    // Blue: B=255, G=0, R=0, X=255
                    color[off..off + 4].copy_from_slice(&[255, 0, 0, 255]);
                }
            }
        }

        let out = CapturedOutput::new(
            "TEST-1".into(),
            0,
            0,
            4,
            4,
            4,
            4,
            16,
            PixelFormat::Xrgb8888,
            color,
            false,
            0,
        );

        // Verify grayscale pixel has R == G == B
        let g_px = out.format.to_rgba([
            out.gray_bytes[0],
            out.gray_bytes[1],
            out.gray_bytes[2],
            out.gray_bytes[3],
        ]);
        assert_eq!(g_px[0], g_px[1]);
        assert_eq!(g_px[1], g_px[2]);

        // Crop 2x2 from x=1..3, y=1..3 -> left half red, right half blue
        let png_bytes = crop_and_encode_png(
            &[out],
            LogicalRect {
                x: 1,
                y: 1,
                width: 2,
                height: 2,
            },
        )
        .expect("crop_and_encode_png should succeed");

        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let decoder = png::Decoder::new(&png_bytes[..]);
        let mut reader = decoder.read_info().unwrap();
        let mut decoded = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut decoded).unwrap();
        assert_eq!(info.width, 2);
        assert_eq!(info.height, 2);
        // Top-left pixel (x=1, y=1) should be red
        assert_eq!(&decoded[0..4], &[255, 0, 0, 255]);
        // Top-right pixel (x=2, y=1) should be blue
        assert_eq!(&decoded[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn test_blur_grayscale_smooths_edge() {
        // 8x4 image: left half black (0), right half white (255)
        let mut color = vec![0u8; 8 * 4 * 4];
        for y in 0..4 {
            for x in 0..8 {
                let off = (y * 8 + x) * 4;
                if x >= 4 {
                    color[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
                } else {
                    color[off..off + 4].copy_from_slice(&[0, 0, 0, 255]);
                }
            }
        }

        let out = CapturedOutput::new(
            "TEST-BLUR".into(),
            0,
            0,
            8,
            4,
            8,
            4,
            32,
            PixelFormat::Xrgb8888,
            color,
            false,
            6,
        );

        // At x=3 (just left of the edge), blurred grayscale should be > 0 and < 200
        let edge_px = out.format.to_rgba([
            out.gray_bytes[3 * 4],
            out.gray_bytes[3 * 4 + 1],
            out.gray_bytes[3 * 4 + 2],
            out.gray_bytes[3 * 4 + 3],
        ]);
        assert!(edge_px[0] > 0 && edge_px[0] < 200);
    }
}
