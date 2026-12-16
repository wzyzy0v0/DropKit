//! Application-icon processing: decode `.ico` / `.png` icons,
//! synthesize installer/uninstaller icons with a corner badge, and
//! extract a high-resolution display image for the wizard header.
//!
//! The software icon itself is never modified: the welcome page
//! shows it as uploaded. Only the setup file icon (arrow-into-tray
//! badge) and the uninstaller file icon (trash-can badge) get the
//! badge: a small Fluent-style line glyph (equal-width strokes,
//! round caps, no background plate or shadow) in the bottom-right
//! corner at roughly a quarter of the frame, so the subject stays
//! readable. Stroke colours adapt to the icon behind them (dark
//! artwork gets white/light-Azure strokes, light artwork gets
//! near-black/Azure). A custom installer or
//! uninstaller icon from the config replaces the synthesized one
//! as-is (no badge added).
//!
//! Synthesized `.ico` files carry PNG-compressed frames at the
//! standard shell sizes up to the source resolution. The installer
//! and uninstaller icons are padded to identical frame lengths so
//! the two stub variants have the same byte length and can share
//! one payload (see `package`).

use crate::error::{Error, Result};

fn bad(msg: impl Into<String>) -> Error {
    Error::Config(vec![format!("app.icon: {}", msg.into())])
}

/// Decoded RGBA image, row-major, 4 bytes per pixel.
#[derive(Debug, Clone, PartialEq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Which corner badge to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconBadge {
    /// Arrow into a tray: the setup file.
    Install,
    /// Minimal trash can: the uninstaller file.
    Uninstall,
}

const STANDARD_SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// Decode a PNG into RGBA (any colour type / bit depth the `png`
/// crate expands; palette and greyscale are expanded too).
pub fn decode_png(data: &[u8]) -> Result<RgbaImage> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder
        .read_info()
        .map_err(|e| bad(format!("cannot decode PNG icon: {e}")))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| bad(format!("cannot decode PNG icon: {e}")))?;
    buf.truncate(info.buffer_size());
    let (width, height) = (info.width, info.height);
    let pixels = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buf
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        other => return Err(bad(format!("unsupported PNG colour type {other:?}"))),
    };
    if pixels.len() != (width * height * 4) as usize {
        return Err(bad("PNG icon decoded to an unexpected size"));
    }
    Ok(RgbaImage {
        width,
        height,
        pixels,
    })
}

/// Encode RGBA as PNG, optionally padded with a `tEXt` chunk to
/// exactly `pad_to` bytes (used to equalize installer/uninstaller
/// frame lengths; decoders ignore the chunk).
pub fn encode_png(image: &RgbaImage, pad_to: Option<usize>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        // Best compression: synthesized frames must fit the stub's
        // resource-section address space (16 KiB on the real stub).
        encoder.set_compression(png::Compression::Best);
        encoder.set_adaptive_filter(png::AdaptiveFilterType::Adaptive);
        let mut writer = encoder
            .write_header()
            .map_err(|e| bad(format!("cannot encode PNG icon: {e}")))?;
        writer
            .write_image_data(&image.pixels)
            .map_err(|e| bad(format!("cannot encode PNG icon: {e}")))?;
        writer
            .finish()
            .map_err(|e| bad(format!("cannot encode PNG icon: {e}")))?;
    }
    if let Some(target) = pad_to {
        if out.len() < target {
            // Insert a tEXt chunk before IEND (last 12 bytes):
            // length(4) + "tEXt" + data + crc(4); data is
            // "Comment\0" + padding.
            let extra = target - out.len();
            if extra < 12 + 8 {
                // Too small for a chunk; pad inside a bigger one by
                // re-encoding is overkill: append after IEND is not
                // valid, so grow the chunk data instead.
                return encode_png_padded(image, target + 64);
            }
            let data_len = extra - 12;
            let mut chunk = Vec::with_capacity(extra);
            chunk.extend_from_slice(&(data_len as u32).to_be_bytes());
            chunk.extend_from_slice(b"tEXt");
            chunk.extend_from_slice(b"Comment\0");
            chunk.resize(8 + data_len, b' ');
            let crc = crc32(&chunk[4..]);
            chunk.extend_from_slice(&crc.to_be_bytes());
            let iend = out.len() - 12;
            out.splice(iend..iend, chunk);
        }
    }
    Ok(out)
}

fn encode_png_padded(image: &RgbaImage, target: usize) -> Result<Vec<u8>> {
    encode_png(image, Some(target))
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Decode one `.ico` frame: PNG-compressed, or a BMP/DIB
/// (32/24 bpp, XOR mask followed by the 1bpp AND mask).
fn decode_ico_frame(data: &[u8]) -> Result<RgbaImage> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return decode_png(data);
    }
    // BITMAPINFOHEADER: height is doubled (XOR + AND masks).
    if data.len() < 40 {
        return Err(bad("icon frame is neither PNG nor a DIB"));
    }
    let u32_at = |off: usize| u32::from_le_bytes(data[off..off + 4].try_into().unwrap());
    let header_size = u32_at(0) as usize;
    let width = u32_at(4) as i32;
    let height2 = u32_at(8) as i32;
    let planes = u16::from_le_bytes(data[12..14].try_into().unwrap());
    let bpp = u16::from_le_bytes(data[14..16].try_into().unwrap());
    if width <= 0 || height2 == 0 || planes != 1 || !(bpp == 32 || bpp == 24) {
        return Err(bad(format!(
            "unsupported icon DIB frame ({width}x{height2}, {bpp} bpp)"
        )));
    }
    let top_down = height2 < 0;
    let height = height2.unsigned_abs() / 2;
    let width = width as u32;
    let bytes_per_pixel = (bpp / 8) as usize;
    let row_stride = ((width as usize * bytes_per_pixel) + 3) & !3;
    let xor_start = header_size;
    let and_start = xor_start + row_stride * height as usize;
    let and_stride = ((width as usize).div_ceil(32)) * 4;
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    for y in 0..height as usize {
        let src_row = if top_down { y } else { height as usize - 1 - y };
        for x in 0..width as usize {
            let src = xor_start + src_row * row_stride + x * bytes_per_pixel;
            let (b, g, r) = (
                *data.get(src).ok_or_else(|| bad("truncated icon DIB"))?,
                *data.get(src + 1).ok_or_else(|| bad("truncated icon DIB"))?,
                *data.get(src + 2).ok_or_else(|| bad("truncated icon DIB"))?,
            );
            let mut a = if bpp == 32 {
                *data.get(src + 3).ok_or_else(|| bad("truncated icon DIB"))?
            } else {
                255
            };
            if a == 0 {
                // No alpha channel in use: fall back to the AND mask.
                let and_byte = data
                    .get(and_start + src_row * and_stride + x / 8)
                    .copied()
                    .unwrap_or(0);
                if and_byte & (0x80 >> (x % 8)) == 0 {
                    a = 255;
                }
            }
            let dst = (y * width as usize + x) * 4;
            pixels[dst..dst + 4].copy_from_slice(&[r, g, b, a]);
        }
    }
    Ok(RgbaImage {
        width,
        height,
        pixels,
    })
}

/// All frames of an `.ico`, decoded, sorted by size ascending.
pub fn decode_ico(data: &[u8]) -> Result<Vec<RgbaImage>> {
    let images = crate::pe_icon::parse_ico(data)?;
    let mut frames: Vec<RgbaImage> = images
        .iter()
        .map(|image| decode_ico_frame(&image.data))
        .collect::<Result<_>>()?;
    frames.sort_by_key(|f| f.width.max(f.height));
    Ok(frames)
}

/// The largest frame of an icon (`.ico` or `.png` bytes), decoded.
/// This is the high-resolution source for display rendering; the
/// small frames are what made the welcome icon blurry when a
/// decoder picked one of them and scaled it up.
pub fn largest_frame(data: &[u8], is_png: bool) -> Result<RgbaImage> {
    if is_png {
        decode_png(data)
    } else {
        decode_ico(data)?
            .into_iter()
            .max_by_key(|f| f.width.max(f.height))
            .ok_or_else(|| bad("icon has no frames"))
    }
}

/// High-resolution display PNG for the wizard header: the original
/// PNG, or the largest `.ico` frame re-encoded as PNG. No badge.
pub fn display_png(data: &[u8], is_png: bool) -> Result<Vec<u8>> {
    if is_png {
        return Ok(data.to_vec());
    }
    // Prefer the largest frame's own PNG bytes when it has them.
    let images = crate::pe_icon::parse_ico(data)?;
    if let Some(image) = images
        .iter()
        .filter(|i| i.data.starts_with(b"\x89PNG\r\n\x1a\n"))
        .max_by_key(|i| if i.width == 0 { 256 } else { i.width as u32 })
    {
        return Ok(image.data.clone());
    }
    encode_png(&largest_frame(data, false)?, None)
}

/// Resize with premultiplied-alpha box averaging when shrinking
/// (area-weighted, no halo) and bilinear interpolation when
/// growing. Non-square sources are letterboxed into the square.
pub fn resize_square(source: &RgbaImage, size: u32) -> RgbaImage {
    let scale = size as f64 / source.width.max(source.height) as f64;
    let w = ((source.width as f64 * scale).round() as u32).clamp(1, size);
    let h = ((source.height as f64 * scale).round() as u32).clamp(1, size);
    let resized = resize(source, w, h);
    if w == size && h == size {
        return resized;
    }
    let mut out = RgbaImage {
        width: size,
        height: size,
        pixels: vec![0u8; (size * size * 4) as usize],
    };
    let (ox, oy) = ((size - w) / 2, (size - h) / 2);
    for y in 0..h {
        for x in 0..w {
            let src = ((y * w + x) * 4) as usize;
            let dst = (((y + oy) * size + (x + ox)) * 4) as usize;
            out.pixels[dst..dst + 4].copy_from_slice(&resized.pixels[src..src + 4]);
        }
    }
    out
}

fn resize(source: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    if source.width == width && source.height == height {
        return source.clone();
    }
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let x_ratio = source.width as f64 / width as f64;
    let y_ratio = source.height as f64 / height as f64;
    for y in 0..height {
        for x in 0..width {
            let dst = ((y * width + x) * 4) as usize;
            if x_ratio >= 1.0 && y_ratio >= 1.0 {
                // Box average over the covered source area,
                // premultiplied so transparent pixels do not
                // bleed their (meaningless) RGB into the result.
                let x0 = x as f64 * x_ratio;
                let x1 = x0 + x_ratio;
                let y0 = y as f64 * y_ratio;
                let y1 = y0 + y_ratio;
                let (mut r, mut g, mut b, mut a, mut total) = (0.0, 0.0, 0.0, 0.0, 0.0);
                let mut sy = y0.floor() as u32;
                while (sy as f64) < y1 && sy < source.height {
                    let wy = ((sy as f64 + 1.0).min(y1) - (sy as f64).max(y0)).max(0.0);
                    let mut sx = x0.floor() as u32;
                    while (sx as f64) < x1 && sx < source.width {
                        let wx = ((sx as f64 + 1.0).min(x1) - (sx as f64).max(x0)).max(0.0);
                        let weight = wx * wy;
                        let src = ((sy * source.width + sx) * 4) as usize;
                        let alpha = source.pixels[src + 3] as f64 / 255.0;
                        r += source.pixels[src] as f64 * alpha * weight;
                        g += source.pixels[src + 1] as f64 * alpha * weight;
                        b += source.pixels[src + 2] as f64 * alpha * weight;
                        a += source.pixels[src + 3] as f64 * weight;
                        total += weight;
                        sx += 1;
                    }
                    sy += 1;
                }
                if total > 0.0 && a > 0.0 {
                    let alpha = a / total;
                    pixels[dst] = ((r / total) / (alpha / 255.0)).round().clamp(0.0, 255.0) as u8;
                    pixels[dst + 1] =
                        ((g / total) / (alpha / 255.0)).round().clamp(0.0, 255.0) as u8;
                    pixels[dst + 2] =
                        ((b / total) / (alpha / 255.0)).round().clamp(0.0, 255.0) as u8;
                    pixels[dst + 3] = alpha.round().clamp(0.0, 255.0) as u8;
                }
            } else {
                // Bilinear, premultiplied.
                let fx = (x as f64 + 0.5) * x_ratio - 0.5;
                let fy = (y as f64 + 0.5) * y_ratio - 0.5;
                let x0 = fx.floor();
                let y0 = fy.floor();
                let (tx, ty) = (fx - x0, fy - y0);
                let sample = |sx: i32, sy: i32| -> [f64; 4] {
                    let sx = sx.clamp(0, source.width as i32 - 1) as u32;
                    let sy = sy.clamp(0, source.height as i32 - 1) as u32;
                    let src = ((sy * source.width + sx) * 4) as usize;
                    let alpha = source.pixels[src + 3] as f64 / 255.0;
                    [
                        source.pixels[src] as f64 * alpha,
                        source.pixels[src + 1] as f64 * alpha,
                        source.pixels[src + 2] as f64 * alpha,
                        source.pixels[src + 3] as f64,
                    ]
                };
                let (x0, y0) = (x0 as i32, y0 as i32);
                let corners = [
                    (sample(x0, y0), (1.0 - tx) * (1.0 - ty)),
                    (sample(x0 + 1, y0), tx * (1.0 - ty)),
                    (sample(x0, y0 + 1), (1.0 - tx) * ty),
                    (sample(x0 + 1, y0 + 1), tx * ty),
                ];
                let mut acc = [0.0f64; 4];
                for (value, weight) in corners {
                    for i in 0..4 {
                        acc[i] += value[i] * weight;
                    }
                }
                if acc[3] > 0.0 {
                    for i in 0..3 {
                        pixels[dst + i] =
                            (acc[i] / (acc[3] / 255.0)).round().clamp(0.0, 255.0) as u8;
                    }
                    pixels[dst + 3] = acc[3].round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    RgbaImage {
        width,
        height,
        pixels,
    }
}

/// Draw the corner badge onto a square frame, in place.
///
/// Fluent-style line glyph, vector-drawn from stroke segments with
/// round caps/joins (distance-to-segment test), equal stroke width,
/// no background plate and no shadow. About a quarter of the frame
/// (minimum size on tiny frames so 16px shell icons stay legible).
/// Colours adapt to the artwork behind the badge: on dark icons the
/// main stroke is white and the accent light Azure; on light or
/// transparent icons the main stroke is near-black and the accent
/// Azure. Supersampled 4x4 per pixel inside the badge box.
pub fn draw_badge(image: &mut RgbaImage, badge: IconBadge) {
    let size = image.width.min(image.height) as f64;
    if size < 8.0 {
        return;
    }
    let badge_size = (size * 0.28).max(8.0).min(size * 0.5);
    let margin = (size * 0.02).max(0.5);
    let x_origin = image.width as f64 - margin - badge_size;
    let y_origin = image.height as f64 - margin - badge_size;
    let stroke = (badge_size * 0.115).max(1.1);

    // Contrast adaptation: average luminance of the opaque artwork
    // behind the badge. Mostly transparent counts as light (the
    // shell surface behind a transparent icon is usually light).
    let (mut lum_sum, mut lum_count) = (0.0f64, 0u32);
    let bx0 = x_origin.max(0.0) as u32;
    let by0 = y_origin.max(0.0) as u32;
    for y in by0..image.height {
        for x in bx0..image.width {
            let i = ((y * image.width + x) * 4) as usize;
            if image.pixels[i + 3] > 128 {
                lum_sum += 0.2126 * image.pixels[i] as f64
                    + 0.7152 * image.pixels[i + 1] as f64
                    + 0.0722 * image.pixels[i + 2] as f64;
                lum_count += 1;
            }
        }
    }
    let dark_backdrop = lum_count > 0 && lum_sum / lum_count as f64 / 255.0 < 0.45;
    let (main_colour, accent_colour): ([u8; 3], [u8; 3]) = if dark_backdrop {
        ([255, 255, 255], [0x4c, 0xc2, 0xff]) // white + light Azure
    } else {
        ([0x1b, 0x1b, 0x1b], [0x0f, 0x6c, 0xbd]) // near-black + Azure
    };

    // Stroke polylines in badge-local coordinates (0..=1).
    // Install: Azure arrow shaft, main chevron + tray.
    // Uninstall: Azure can handle, main lid + body + slats.
    type Polylines = &'static [&'static [(f64, f64)]];
    let (accent_lines, main_lines): (Polylines, Polylines) = match badge {
        IconBadge::Install => (
            &[&[(0.50, 0.05), (0.50, 0.60)]],
            &[
                &[(0.23, 0.38), (0.50, 0.65), (0.77, 0.38)],
                &[
                    (0.15, 0.62),
                    (0.09, 0.82),
                    (0.21, 0.93),
                    (0.79, 0.93),
                    (0.91, 0.82),
                    (0.85, 0.62),
                ],
            ],
        ),
        IconBadge::Uninstall => (
            &[&[(0.37, 0.17), (0.37, 0.09), (0.63, 0.09), (0.63, 0.17)]],
            &[
                &[(0.08, 0.26), (0.92, 0.26)],
                &[(0.19, 0.40), (0.25, 0.88), (0.75, 0.88), (0.81, 0.40)],
                &[(0.41, 0.50), (0.43, 0.75)],
                &[(0.59, 0.50), (0.57, 0.75)],
            ],
        ),
    };
    let segment_distance = |px: f64, py: f64, a: (f64, f64), b: (f64, f64)| -> f64 {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len_sq = dx * dx + dy * dy;
        let t = if len_sq > 0.0 {
            (((px - a.0) * dx + (py - a.1) * dy) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (cx, cy) = (a.0 + t * dx, a.1 + t * dy);
        ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
    };
    let covered = |lines: &[&[(f64, f64)]], u: f64, v: f64| -> bool {
        let half = stroke / badge_size / 2.0;
        lines.iter().any(|line| {
            line.windows(2)
                .any(|pair| segment_distance(u, v, pair[0], pair[1]) <= half)
        })
    };

    let x0 = (x_origin - 1.0).floor().max(0.0) as u32;
    let y0 = (y_origin - 1.0).floor().max(0.0) as u32;
    let x1 = ((x_origin + badge_size + 1.0).ceil() as u32).min(image.width);
    let y1 = ((y_origin + badge_size + 1.0).ceil() as u32).min(image.height);
    for y in y0..y1 {
        for x in x0..x1 {
            let (mut accent_cov, mut main_cov) = (0.0, 0.0);
            for sy in 0..4 {
                for sx in 0..4 {
                    let u = (x as f64 + (sx as f64 + 0.5) / 4.0 - x_origin) / badge_size;
                    let v = (y as f64 + (sy as f64 + 0.5) / 4.0 - y_origin) / badge_size;
                    if covered(accent_lines, u, v) {
                        accent_cov += 1.0 / 16.0;
                    }
                    if covered(main_lines, u, v) {
                        main_cov += 1.0 / 16.0;
                    }
                }
            }
            if accent_cov == 0.0 && main_cov == 0.0 {
                continue;
            }
            let dst = ((y * image.width + x) * 4) as usize;
            let mut px = [
                image.pixels[dst] as f64,
                image.pixels[dst + 1] as f64,
                image.pixels[dst + 2] as f64,
                image.pixels[dst + 3] as f64,
            ];
            // Accent first, main stroke over it (the arrow shaft
            // passes behind the chevron, as in the reference).
            let over = |px: &mut [f64; 4], colour: [u8; 3], coverage: f64| {
                if coverage <= 0.0 {
                    return;
                }
                let base_alpha = px[3] / 255.0;
                let out_alpha = coverage + base_alpha * (1.0 - coverage);
                for i in 0..3 {
                    px[i] = if out_alpha > 0.0 {
                        (colour[i] as f64 * coverage + px[i] * base_alpha * (1.0 - coverage))
                            / out_alpha
                    } else {
                        0.0
                    };
                }
                px[3] = out_alpha * 255.0;
            };
            over(&mut px, accent_colour, accent_cov);
            over(&mut px, main_colour, main_cov);
            for i in 0..4 {
                image.pixels[dst + i] = px[i].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Frame sizes to synthesize for a source whose largest dimension
/// is `source_size`: standard shell sizes up to the source, at
/// least the source size itself (capped at 256).
fn frame_sizes(source_size: u32) -> Vec<u32> {
    let cap = source_size.min(256);
    let mut sizes: Vec<u32> = STANDARD_SIZES.into_iter().filter(|&s| s <= cap).collect();
    if sizes.last() != Some(&cap) && cap >= 16 {
        sizes.push(cap);
    }
    if sizes.is_empty() {
        sizes.push(cap.max(1));
    }
    sizes
}

/// Build an `.ico` (PNG frames) from icon bytes, drawing `badge`
/// when given. `None` re-frames a custom icon as-is at the
/// standard sizes. Frames come from the largest source frame,
/// downscaled per size, so small frames stay crisp.
pub fn synthesize_ico(data: &[u8], is_png: bool, badge: Option<IconBadge>) -> Result<Vec<u8>> {
    let source = largest_frame(data, is_png)?;
    let sizes = frame_sizes(source.width.max(source.height));
    let mut frames: Vec<(u32, Vec<u8>)> = Vec::new();
    for size in sizes {
        let mut frame = resize_square(&source, size);
        if let Some(badge) = badge {
            draw_badge(&mut frame, badge);
        }
        frames.push((size, encode_png(&frame, None)?));
    }
    Ok(build_ico(&frames))
}

fn build_ico(frames: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(frames.len() as u16).to_le_bytes());
    let mut offset = 6 + frames.len() * 16;
    for (size, data) in frames {
        out.push(if *size >= 256 { 0 } else { *size as u8 });
        out.push(if *size >= 256 { 0 } else { *size as u8 });
        out.push(0); // colour count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bit count
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += data.len();
    }
    for (_, data) in frames {
        out.extend_from_slice(data);
    }
    out
}

/// Pad two synthesized icons (same frame sizes) so every frame has
/// the same byte length in both. The installer and uninstaller
/// stubs then have identical length and share one payload.
pub fn equalize_ico_pair(a: &[u8], b: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let frames_a = crate::pe_icon::parse_ico(a)?;
    let frames_b = crate::pe_icon::parse_ico(b)?;
    if frames_a.len() != frames_b.len()
        || frames_a
            .iter()
            .zip(&frames_b)
            .any(|(x, y)| x.width != y.width || x.height != y.height)
    {
        return Err(bad(
            "installer and uninstaller icons have different frame sizes",
        ));
    }
    let mut padded_a = Vec::new();
    let mut padded_b = Vec::new();
    for (x, y) in frames_a.iter().zip(&frames_b) {
        let size = if x.width == 0 { 256 } else { x.width as u32 };
        let target = x.data.len().max(y.data.len());
        let pad = |data: &[u8]| -> Result<Vec<u8>> {
            if data.len() == target {
                Ok(data.to_vec())
            } else {
                // Re-encode through RGBA so the tEXt padding lands
                // in a fresh PNG of exactly `target` bytes (or a
                // little over, then equalize again below).
                let image = decode_ico_frame(data)?;
                encode_png(&image, Some(target))
            }
        };
        padded_a.push((size, pad(&x.data)?));
        padded_b.push((size, pad(&y.data)?));
    }
    // A frame that could not pad exactly (tiny difference) may
    // have grown past its pair; pad the pair up to match.
    for (x, y) in padded_a.iter_mut().zip(padded_b.iter_mut()) {
        let target = x.1.len().max(y.1.len());
        for frame in [&mut x.1, &mut y.1] {
            if frame.len() < target {
                let image = decode_png(frame)?;
                *frame = encode_png(&image, Some(target))?;
            }
        }
    }
    let out_a = build_ico(&padded_a);
    let out_b = build_ico(&padded_b);
    debug_assert_eq!(out_a.len(), out_b.len());
    Ok((out_a, out_b))
}

/// RGBA pixels of the icon rendered at exactly `size` square,
/// from the largest frame (fallback wizard header at display DPI).
pub fn icon_rgba_at(data: &[u8], is_png: bool, size: u32) -> Result<RgbaImage> {
    Ok(resize_square(&largest_frame(data, is_png)?, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_png(size: u32, colour: [u8; 4]) -> Vec<u8> {
        let image = RgbaImage {
            width: size,
            height: size,
            pixels: colour.repeat((size * size) as usize),
        };
        encode_png(&image, None).unwrap()
    }

    #[test]
    fn badge_synthesis_frames_and_equalize() {
        let png = solid_png(256, [30, 120, 200, 255]);
        let install = synthesize_ico(&png, true, Some(IconBadge::Install)).unwrap();
        let uninstall = synthesize_ico(&png, true, Some(IconBadge::Uninstall)).unwrap();
        let frames = decode_ico(&install).unwrap();
        let sizes: Vec<u32> = frames.iter().map(|f| f.width).collect();
        assert_eq!(sizes, vec![16, 20, 24, 32, 40, 48, 64, 128, 256]);
        // Badge: bottom-right of the 256 frame is Azure/white, the
        // top-left keeps the source colour (subject untouched).
        let big = frames.last().unwrap();
        let px = |x: u32, y: u32| {
            let i = ((y * big.width + x) * 4) as usize;
            [
                big.pixels[i],
                big.pixels[i + 1],
                big.pixels[i + 2],
                big.pixels[i + 3],
            ]
        };
        assert_eq!(px(4, 4), [30, 120, 200, 255]);
        // Line badge in the bottom-right quarter: accent (light
        // Azure on this mid-dark source) and white main strokes
        // present, but most of the corner keeps the source colour
        // (no background plate).
        let (mut accent, mut main, mut untouched) = (0, 0, 0);
        for y in 192..256 {
            for x in 192..256 {
                let p = px(x, y);
                if p[2] > 220 && p[0] < 130 {
                    accent += 1;
                } else if p[0] > 230 && p[1] > 230 && p[2] > 230 {
                    main += 1;
                } else if p == [30, 120, 200, 255] {
                    untouched += 1;
                }
            }
        }
        assert!(accent > 20, "install badge accent missing: {accent}");
        assert!(main > 20, "install badge main stroke missing: {main}");
        assert!(
            untouched > 2000,
            "badge must not paint a plate: {untouched}"
        );
        let (a, b) = equalize_ico_pair(&install, &uninstall).unwrap();
        assert_eq!(a.len(), b.len());
        // Padded frames still decode.
        assert_eq!(decode_ico(&a).unwrap().len(), 9);
        assert_eq!(decode_ico(&b).unwrap().len(), 9);
        // Synthesized icons must fit the stub resource section.
        assert!(install.len() < 16384, "install ico {} bytes", install.len());
        let hello = include_bytes!("../../../examples/hello-app/hello.ico");
        let hello_install = synthesize_ico(hello, false, Some(IconBadge::Install)).unwrap();
        assert!(
            hello_install.len() < 16384,
            "hello install ico {} bytes",
            hello_install.len()
        );
        // Custom icon re-framed without a badge keeps its colour.
        let custom = synthesize_ico(&png, true, None).unwrap();
        let frame = decode_ico(&custom).unwrap().pop().unwrap();
        let i = ((240 * frame.width + 240) * 4) as usize;
        assert_eq!(&frame.pixels[i..i + 4], &[30, 120, 200, 255]);
    }

    #[test]
    fn display_png_uses_largest_frame() {
        let png = solid_png(128, [10, 20, 30, 255]);
        let ico = synthesize_ico(&png, true, None).unwrap();
        let display = display_png(&ico, false).unwrap();
        let decoded = decode_png(&display).unwrap();
        assert_eq!((decoded.width, decoded.height), (128, 128));
        assert_eq!(display_png(&png, true).unwrap(), png);
        let at54 = icon_rgba_at(&ico, false, 54).unwrap();
        assert_eq!((at54.width, at54.height), (54, 54));
    }

    #[test]
    fn dib_frame_decodes() {
        // 2x2 32bpp DIB, bottom-up, XOR then AND mask.
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&2i32.to_le_bytes());
        dib.extend_from_slice(&4i32.to_le_bytes()); // doubled height
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.resize(40, 0);
        // Bottom row (blue, white), top row (red, green) as BGRA.
        for px in [
            [255, 0, 0, 255],
            [255, 255, 255, 255],
            [0, 0, 255, 255],
            [0, 255, 0, 255],
        ] {
            dib.extend_from_slice(&px);
        }
        dib.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]); // AND rows
        let image = decode_ico_frame(&dib).unwrap();
        assert_eq!(&image.pixels[0..4], &[255, 0, 0, 255]); // top-left red
        assert_eq!(&image.pixels[4..8], &[0, 255, 0, 255]); // top-right green
    }
}
