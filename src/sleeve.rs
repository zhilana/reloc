use std::{
    f32::consts::TAU,
    io::{Cursor, Read},
};

use crate::state::ArtMode;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Limits};
use ratatui::{Frame, buffer::Buffer, layout::Rect, style::Color};
use reqwest::{Url, blocking::Client};

const BODY_LIMIT: usize = 4 * 1024 * 1024;
const PIXEL_LIMIT: u64 = 4 * 1024 * 1024;
const SAMPLE_SIDE: u32 = 192;

/// An area-sampling table of the actual photograph. The extra zero column/row
/// lets a terminal cell average any footprint with four lookups, even on resize.
#[derive(Debug)]
pub struct Cover {
    width: usize,
    height: usize,
    aspect: f32,
    sums: Box<[u32]>,
}

fn thumbnail_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "Invalid thumbnail URL".to_owned())?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !matches!(
            url.host_str(),
            Some(
                "i.ytimg.com"
                    | "i1.ytimg.com"
                    | "i2.ytimg.com"
                    | "i3.ytimg.com"
                    | "i4.ytimg.com"
                    | "img.youtube.com"
                    | "yt3.ggpht.com"
                    | "yt3.googleusercontent.com"
                    | "lh3.googleusercontent.com"
                    | "lh4.googleusercontent.com"
                    | "lh5.googleusercontent.com"
                    | "lh6.googleusercontent.com"
            )
        )
    {
        return Err("Artwork must come from a YouTube thumbnail CDN over HTTPS".into());
    }
    Ok(url)
}

/// The caller must supply an anonymous media client with redirects disabled
/// (`Policy::none()`) and bounded connection/request timeouts. These are
/// client-level reqwest settings. Errors omit potentially signed thumbnail URLs.
pub fn fetch(client: &Client, url: &str) -> Result<Cover, String> {
    let url = thumbnail_url(url)?;
    let response = client
        .get(url.clone())
        .send()
        .map_err(|_| "Artwork connection failed".to_owned())?;
    if response.url() != &url || response.status().is_redirection() {
        return Err("Artwork redirects are not followed".into());
    }
    if !response.status().is_success() {
        return Err(format!(
            "Artwork request returned {}",
            response.status().as_u16()
        ));
    }
    let length = response.content_length();
    let bytes = read_body(response, length)?;
    decode(&bytes)
}

fn read_body(body: impl Read, length: Option<u64>) -> Result<Vec<u8>, String> {
    if length.is_some_and(|n| n > BODY_LIMIT as u64) {
        return Err("Artwork file is too large".into());
    }
    let mut bytes = Vec::with_capacity(length.unwrap_or(0) as usize);
    body.take(BODY_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read artwork".to_owned())?;
    if bytes.len() > BODY_LIMIT {
        return Err("Artwork file is too large".into());
    }
    Ok(bytes)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Cover, String> {
    let format = match image::guess_format(bytes) {
        Ok(f @ (ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP)) => f,
        _ => return Err("Unsupported artwork format".into()),
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(48 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|_| "Invalid or oversized artwork".to_owned())?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > PIXEL_LIMIT {
        return Err("Artwork dimensions exceed the thumbnail limit".into());
    }
    let image =
        DynamicImage::from_decoder(decoder).map_err(|_| "Could not decode artwork".to_owned())?;
    let image = if width.max(height) > SAMPLE_SIDE {
        image.thumbnail(SAMPLE_SIDE, SAMPLE_SIDE)
    } else {
        image
    };
    let (w, h) = (image.width() as usize, image.height() as usize);
    let stride = w + 1;
    let mut sums = vec![0u32; stride * (h + 1)];
    for y in 0..h {
        let mut row = 0;
        for x in 0..w {
            let [r, g, b, a] = image.get_pixel(x as u32, y as u32).0.map(u32::from);
            let luma = (54 * r + 183 * g + 19 * b + 128) >> 8;
            row += (luma * a + 127) / 255;
            let at = (y + 1) * stride + x + 1;
            sums[at] = sums[at - stride] + row;
        }
    }
    Ok(Cover {
        width: w,
        height: h,
        aspect: width as f32 / height as f32,
        sums: sums.into_boxed_slice(),
    })
}

impl Cover {
    fn sample(&self, x: usize, y: usize, cols: usize, rows: usize) -> u8 {
        let left = x * self.width / cols;
        let right = ((x + 1) * self.width / cols).max(left + 1);
        let top = y * self.height / rows;
        let bottom = ((y + 1) * self.height / rows).max(top + 1);
        let stride = self.width + 1;
        let lower = self.sums[bottom * stride + right] - self.sums[bottom * stride + left];
        let upper = self.sums[top * stride + right] - self.sums[top * stride + left];
        ((lower - upper) / ((bottom - top) * (right - left)) as u32) as u8
    }
}

fn grey(v: u8) -> Color {
    Color::Rgb(v, v, v)
}

fn ink(buf: &mut Buffer, x: u16, y: u16, glyph: u8, face: u8, paper: u8) {
    buf[(x, y)]
        .set_char(char::from(glyph))
        .set_fg(grey(face))
        .set_bg(grey(paper));
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

/// Use one cell's width to half its height: a square sleeve occupies roughly
/// twice as many columns as rows. No center crop, including non-square artwork.
pub fn draw_cover(f: &mut Frame, area: Rect, cover: &Cover) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    let spine = if area.width >= 9 && area.height >= 4 {
        2
    } else {
        0
    };
    let heel = u16::from(spine != 0);
    let max_w = (area.width - spine).min(144);
    let max_h = (area.height - heel).min(72);
    let cell_aspect = cover.aspect * 2.;
    let w = max_w.min((f32::from(max_h) * cell_aspect).round().max(1.) as u16);
    let h = max_h.min((f32::from(max_w) / cell_aspect).round().max(1.) as u16);
    let mount = centered(area, w + spine, h + heel);
    let buf = f.buffer_mut();
    const DENSITY: &[u8] = b" .,:;-~=+*ox%#@";
    for y in 0..h {
        for x in 0..w {
            let v = u32::from(cover.sample(x.into(), y.into(), w.into(), h.into()));
            let glyph = DENSITY[v as usize * (DENSITY.len() - 1) / 255];
            // Keep shadow detail in the ink and continuous tone in the stock;
            // unlike an ASCII ramp alone, fine facial features survive small panes.
            let stock = (v * v * 165 / (255 * 255)) as u8;
            let pigment = (70 + v * 185 / 255) as u8;
            ink(buf, mount.x + x, mount.y + y, glyph, pigment, stock);
        }
        if spine != 0 {
            let x = mount.x + w;
            let depth = (y as u32 * 42 / u32::from(h)) as u8;
            ink(
                buf,
                x,
                mount.y + y,
                if y == 0 { b'\\' } else { b'|' },
                198 - depth,
                60 - depth,
            );
            if y > 0 {
                ink(
                    buf,
                    x + 1,
                    mount.y + y,
                    if y == 1 { b'\\' } else { b':' },
                    88 - depth,
                    21,
                );
            }
        }
    }
    if heel != 0 {
        let y = mount.y + h;
        for x in 0..=w {
            let glyph = if x == 0 {
                b'\\'
            } else if x == w {
                b'/'
            } else {
                b'='
            };
            ink(
                buf,
                mount.x + x,
                y,
                glyph,
                (126 - 49 * u32::from(x) / u32::from(w)) as u8,
                27,
            );
        }
    }
}

// A projected circular groove's local tangent in terminal-cell coordinates.
fn tangent(u: f32, v: f32, squash: f32) -> u8 {
    let dx = v.abs();
    let dy = u.abs() * squash;
    if dy < dx * 0.36 {
        b'-'
    } else if dx < dy * 0.42 {
        b'|'
    } else if u * v > 0. {
        b'/'
    } else {
        b'\\'
    }
}

/// Phonograph platter viewed from above the front lip. Geometry, illumination,
/// eccentric pressing and rotating label marks share the same record coordinates.
/// No clock reads: passing the same frame gives exactly the same pressing.
pub fn draw_record(f: &mut Frame, area: Rect, frame: usize) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    let width = area.width.min(140).min(area.height.saturating_mul(4));
    let height = area.height.min((width + 2) / 3 + 2);
    let stage = centered(area, width, height);
    let w = f32::from(width);
    let h = f32::from(height);
    let wall = (w * 0.035).clamp(0.65, 2.4).min(h * 0.18);
    let rx = (w * 0.49).max(0.55);
    let ry = (rx * 0.32).min((h - wall) / 2.).max(0.5);
    let cx = w / 2.;
    let cy = (h - wall) / 2.;
    let phase = (frame % 96) as f32 * (TAU / 96.);
    let (spin_y, spin_x) = phase.sin_cos();
    let (light_y, light_x) = (0.82 + spin_y * 0.33).sin_cos();
    let turns = (ry * 0.81).clamp(2.4, 11.);
    let buf = f.buffer_mut();
    for y in 0..height {
        let v = (f32::from(y) + 0.5 - cy) / ry;
        for x in 0..width {
            let u = (f32::from(x) + 0.5 - cx) / rx;
            let r2 = u * u + v * v;
            let (glyph, front, back) = if r2 > 1. {
                let low = v - wall / ry;
                if v <= 0. || u * u + low.max(0.).powi(2) > 1. {
                    continue;
                }
                // Bright knurling on the machined metal underneath the vinyl.
                let strobe = (x as usize + frame % 96 / 2) % 3;
                if strobe == 0 {
                    (b'/', 143, 46)
                } else {
                    (b'=', 87, 24)
                }
            } else {
                let r = r2.sqrt();
                let local_x = u * spin_x + v * spin_y;
                let local_y = v * spin_x - u * spin_y;
                let tangent = tangent(u, v, ry / rx);
                if (f32::from(x) + 0.5 - cx).abs() <= 0.51 && (f32::from(y) + 0.5 - cy).abs() <= 0.5
                {
                    (b'o', 255, 59) // polished spindle in the punched hole
                } else if r < 0.315 {
                    // A two-stock paper label, overprinted with two sweeping rules.
                    let stock = if local_y < -0.045 { 177 } else { 125 };
                    let rules = (local_y - 0.08).abs() < 0.035 || (local_y + 0.17).abs() < 0.03;
                    if rules {
                        (b'=', 53, stock)
                    } else if local_x > 0.12 {
                        (b':', 93, stock)
                    } else {
                        (b'.', 226, stock)
                    }
                } else {
                    // Paired anisotropic highlights rake across the spiral. A slight
                    // off-center press makes the groove highlights track the rotation.
                    let beam = ((u * light_x + v * light_y) / r).abs().min(1.);
                    let light = beam.powi(8);
                    let groove = ((r + 0.016 * local_x) * turns).fract();
                    let ridge = groove < 0.32;
                    let band = (r - 0.59).abs() < 0.014 || (r - 0.81).abs() < 0.012;
                    if r > 0.962 {
                        (tangent, (125. + light * 104.) as u8, 41)
                    } else if r < 0.375 || band {
                        (tangent, (66. + light * 113.) as u8, 16)
                    } else {
                        let glyph = if ridge {
                            tangent
                        } else if light > 0.48 {
                            b':'
                        } else {
                            b'.'
                        };
                        let fg = if ridge { 110. } else { 59. } + light * 106.;
                        (glyph, fg as u8, (20. + light * 59.) as u8)
                    }
                }
            };
            ink(buf, stage.x + x, stage.y + y, glyph, front, back);
        }
    }
}

/// Sculpted 3D oblique-extruded ASCII `RELOC` wordmark with a sweeping
/// monochrome studio sheen. Deterministic per frame, pure ASCII glyphs.
pub fn draw_logo_3d(f: &mut Frame, area: Rect, frame: usize) {
    let area = area.intersection(f.area());
    if area.width < 12 || area.height < 3 {
        return;
    }
    const FONT: [&[u8]; 5] = [
        b"#####.    ######    ##....    .####.    .#####",
        b"##..##    ##....    ##....    ##..##    ##....",
        b"#####.    #####.    ##....    ##..##    ##....",
        b"##.##.    ##....    ##....    ##..##    ##....",
        b"##..##    ######    ######    .####.    .#####",
    ];
    let gw = FONT[0].len() as u16;
    let gh = FONT.len() as u16;
    let buf = f.buffer_mut();
    if area.width < gw + 3 || area.height < gh + 2 {
        let text = b"R E L O C";
        let w = (text.len() as u16).min(area.width);
        let stage = centered(area, w, 1);
        let sweep = (frame % 48) as i32 - 8;
        for x in 0..w {
            let d = (x as i32 - sweep).abs();
            let v = if d <= 2 {
                255
            } else if d <= 5 {
                215
            } else {
                172
            };
            ink(buf, stage.x + x, stage.y, text[x as usize], v, 10);
        }
        return;
    }
    let total_w = gw + 2;
    let total_h = gh + 2;
    let stage = centered(area, total_w, total_h);
    let sweep = ((frame % 84) as f32 / 84.) * (f32::from(total_w) + 18.) - 9.;
    let solid = |x: isize, y: isize| -> bool {
        if x < 0 || y < 0 || x >= gw as isize || y >= gh as isize {
            return false;
        }
        FONT[y as usize][x as usize] == b'#'
    };
    // Back-to-front clean 3D extrusion: cast shadow -> beveled metallic wall -> lit front face.
    let layers: [(u16, u16, u8, u8, u8); 3] = [
        (2, 2, b'.', 52, 9),
        (1, 1, b':', 118, 26),
        (0, 0, b'#', 242, 74),
    ];
    for (dx, dy, base_glyph, base_fg, base_bg) in layers {
        for y in 0..gh {
            for x in 0..gw {
                if !solid(x as isize, y as isize) {
                    continue;
                }
                let px = stage.x + x + dx;
                let py = stage.y + y + dy;
                if px >= area.right() || py >= area.bottom() {
                    continue;
                }
                if dx == 0 && dy == 0 {
                    let diag = f32::from(x) + f32::from(y) * 1.5;
                    let beam = (1. - ((diag - sweep).abs() / 5.5)).clamp(0., 1.);
                    let top_edge = !solid(x as isize, y as isize - 1);
                    let glyph = if beam > 0.58 {
                        b'@'
                    } else if top_edge {
                        b'#'
                    } else {
                        b'='
                    };
                    let shade = (232 - y * 10) as f32 + beam * 23.;
                    let bg = (56 - y * 6) as f32 + beam * 76.;
                    ink(
                        buf,
                        px,
                        py,
                        glyph,
                        shade.min(255.) as u8,
                        bg.min(168.) as u8,
                    );
                } else {
                    let glyph = if dx == 1 && !solid(x as isize + 1, y as isize) {
                        b'\\'
                    } else if dx == 1 && !solid(x as isize, y as isize + 1) {
                        b'='
                    } else {
                        base_glyph
                    };
                    ink(buf, px, py, glyph, base_fg, base_bg);
                }
            }
        }
    }
}

/// High-resolution monochrome Braille (2x4 subpixels per cell) inside a 3D cardboard
/// album sleeve. Uses 4x4 Bayer dithering for crisp photographic detail in pure grayscale.
pub fn draw_cover_braille(f: &mut Frame, area: Rect, cover: &Cover) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    let spine = if area.width >= 9 && area.height >= 4 {
        2
    } else {
        0
    };
    let heel = u16::from(spine != 0);
    let max_w = (area.width - spine).min(144);
    let max_h = (area.height - heel).min(72);
    let cell_aspect = cover.aspect * 2.;
    let w = max_w.min((f32::from(max_h) * cell_aspect).round().max(1.) as u16);
    let h = max_h.min((f32::from(max_w) / cell_aspect).round().max(1.) as u16);
    let mount = centered(area, w + spine, h + heel);
    let buf = f.buffer_mut();
    const BAYER: [[u8; 4]; 4] = [
        [15, 135, 45, 165],
        [195, 75, 225, 105],
        [60, 180, 30, 150],
        [240, 120, 210, 90],
    ];
    const DOTS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
    let sub_w = usize::from(w) * 2;
    let sub_h = usize::from(h) * 4;
    for y in 0..h {
        for x in 0..w {
            let mut mask = 0u8;
            let mut sum = 0u32;
            let mut max_v = 0u32;
            for dy in 0..4usize {
                for dx in 0..2usize {
                    let sx = usize::from(x) * 2 + dx;
                    let sy = usize::from(y) * 4 + dy;
                    let v = u32::from(cover.sample(sx, sy, sub_w, sub_h));
                    sum += v;
                    if v > max_v {
                        max_v = v;
                    }
                    let threshold = u32::from(BAYER[sy & 3][sx & 3]);
                    if v > threshold {
                        mask |= DOTS[dy][dx];
                    }
                }
            }
            let avg = sum / 8;
            let ch = char::from_u32(0x2800 + u32::from(mask)).unwrap_or(' ');
            let bg = (avg * avg * 96 / (255 * 255)) as u8;
            let fg = (95 + max_v * 160 / 255).min(255) as u8;
            buf[(mount.x + x, mount.y + y)]
                .set_char(ch)
                .set_fg(grey(fg))
                .set_bg(grey(bg));
        }
        if spine != 0 {
            let x = mount.x + w;
            let depth = (y as u32 * 42 / u32::from(h)) as u8;
            ink(
                buf,
                x,
                mount.y + y,
                if y == 0 { b'\\' } else { b'|' },
                198 - depth,
                60 - depth,
            );
            if y > 0 {
                ink(
                    buf,
                    x + 1,
                    mount.y + y,
                    if y == 1 { b'\\' } else { b':' },
                    88 - depth,
                    21,
                );
            }
        }
    }
    if heel != 0 {
        let y = mount.y + h;
        for x in 0..=w {
            let glyph = if x == 0 {
                b'\\'
            } else if x == w {
                b'/'
            } else {
                b'='
            };
            ink(
                buf,
                mount.x + x,
                y,
                glyph,
                (126 - 49 * u32::from(x) / u32::from(w)) as u8,
                27,
            );
        }
    }
}

pub fn draw_cover_mode(f: &mut Frame, area: Rect, cover: &Cover, mode: ArtMode) {
    match mode {
        ArtMode::Braille => draw_cover_braille(f, area, cover),
        ArtMode::Ascii | ArtMode::Turntable => draw_cover(f, area, cover),
    }
}

/// Real photograph inside a 3D cardboard album jacket with a spinning 3D vinyl
/// disc sliding out from behind its right spine.
#[cfg(test)]
pub fn draw_sleeve_vinyl_3d(
    f: &mut Frame,
    area: Rect,
    cover: &Cover,
    frame: usize,
    spinning: bool,
) {
    draw_sleeve_vinyl_3d_mode(f, area, cover, frame, spinning, ArtMode::Ascii);
}

pub fn draw_sleeve_vinyl_3d_mode(
    f: &mut Frame,
    area: Rect,
    cover: &Cover,
    frame: usize,
    spinning: bool,
    mode: ArtMode,
) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    if mode == ArtMode::Turntable {
        draw_turntable_3d(f, area, frame, spinning);
        return;
    }
    if area.width < 24 || area.height < 8 {
        draw_cover_mode(f, area, cover, mode);
        return;
    }
    let spine: u16 = 2;
    let heel: u16 = 1;
    let peek = (area.width / 4).clamp(5, 13);
    let max_w = area.width.saturating_sub(spine + peek).min(120);
    let max_h = area.height.saturating_sub(heel).min(60);
    let cell_aspect = cover.aspect * 2.;
    let w = max_w.min((f32::from(max_h) * cell_aspect).round().max(1.) as u16);
    let h = max_h.min((f32::from(max_w) / cell_aspect).round().max(1.) as u16);
    let total_w = (w + spine + peek).min(area.width);
    let total_h = (h + heel).min(area.height);
    let stage = centered(area, total_w, total_h);

    // Draw the 3D vinyl disc emerging behind the sleeve's right edge.
    let buf = f.buffer_mut();
    let ry = (f32::from(h) * 0.46).max(2.5);
    let rx = (ry * 1.95).max(4.5);
    let cx = f32::from(stage.x + w) + f32::from(peek) - rx * 0.88;
    let cy = f32::from(stage.y) + f32::from(h) * 0.5;
    let spin_frame = if spinning { frame } else { 14 };
    let phase = (spin_frame % 96) as f32 * (TAU / 96.);
    let (spin_y, spin_x) = phase.sin_cos();
    let (light_y, light_x) = (0.65 + spin_y * 0.32).sin_cos();
    let turns = (ry * 0.9).clamp(3., 9.);

    let disc_left = stage.x + w;
    let disc_right = stage.right();
    for y in stage.y..stage.y + h {
        let v = (f32::from(y) + 0.5 - cy) / ry;
        for x in disc_left..disc_right {
            let u = (f32::from(x) + 0.5 - cx) / rx;
            let r2 = u * u + v * v;
            if r2 > 1. {
                continue;
            }
            let r = r2.sqrt().max(0.001);
            let local_x = u * spin_x + v * spin_y;
            let local_y = v * spin_x - u * spin_y;
            let tan = tangent(u, v, ry / rx);
            let (glyph, front, back) = if r < 0.34 {
                let stock = if local_y < 0. { 172 } else { 122 };
                (
                    if (local_y - 0.08).abs() < 0.05 {
                        b'='
                    } else {
                        b':'
                    },
                    46,
                    stock,
                )
            } else {
                let beam = ((u * light_x + v * light_y) / r).abs().min(1.);
                let light = beam.powi(6);
                let groove = ((r + 0.018 * local_x) * turns).fract();
                if r > 0.93 {
                    (tan, (148. + light * 98.) as u8, 42)
                } else if groove < 0.35 {
                    (tan, (104. + light * 118.) as u8, (18. + light * 48.) as u8)
                } else {
                    (
                        if light > 0.45 { b':' } else { b'.' },
                        (62. + light * 102.) as u8,
                        (14. + light * 40.) as u8,
                    )
                }
            };
            ink(buf, x, y, glyph, front, back);
        }
    }

    // Paint the real 3D cardboard sleeve cleanly on top of the vinyl's left half.
    let sleeve_rect = Rect::new(stage.x, stage.y, w + spine, h + heel);
    draw_cover_mode(f, sleeve_rect, cover, mode);
}

/// 3D audiophile turntable deck: machined monochrome plinth, spinning vinyl platter,
/// and an animated S-curved tonearm that engages the grooves while playing.
pub fn draw_turntable_3d(f: &mut Frame, area: Rect, frame: usize, playing: bool) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    let spin = if playing { frame } else { 12 };
    if area.width < 34 || area.height < 11 {
        draw_record(f, area, spin);
        return;
    }
    let pw = area.width.min(62);
    let ph = area.height.min(18);
    let stage = centered(area, pw, ph);
    let buf = f.buffer_mut();

    // 3D beveled plinth frame (top chamfer + side deck body + lower shadow skirt).
    let top = stage.y;
    let bot = stage.bottom() - 1;
    let left = stage.x;
    let right = stage.right() - 1;
    for y in top..=bot {
        for x in left..=right {
            if y == top {
                let g = if x == left {
                    b'/'
                } else if x == right {
                    b'\\'
                } else {
                    b'-'
                };
                let fg = if x < left + pw / 2 { 132 } else { 88 };
                ink(buf, x, y, g, fg, 14);
            } else if y == bot {
                let g = if x == left {
                    b'\\'
                } else if x == right {
                    b'/'
                } else {
                    b'='
                };
                ink(buf, x, y, g, 74, 16);
            } else if y == bot - 1 {
                let g = if x == left || x == right { b'|' } else { b'_' };
                ink(buf, x, y, g, 58, 12);
            } else if x == left {
                ink(buf, x, y, b'|', 112, 14);
            } else if x == right {
                ink(buf, x, y, b'|', 68, 12);
            } else {
                ink(buf, x, y, b' ', 40, 11);
            }
        }
    }

    // Spinning platter sits cleanly inside the left/center of the plinth.
    let arm_room = (pw / 6).clamp(5, 8);
    let platter_h = ph.saturating_sub(3);
    let platter_w = pw
        .saturating_sub(arm_room + 4)
        .min(platter_h.saturating_mul(3));
    let platter = Rect::new(stage.x + 2, stage.y + 1, platter_w.max(8), platter_h);
    draw_record(f, platter, spin);

    // 3D tonearm gimbal & S-curve arm on the right deck quadrant.
    let buf = f.buffer_mut();
    let pivot_x = right.saturating_sub(3);
    let pivot_y = top + 2;
    if pivot_x > platter.x + 4 && pivot_y + 4 < bot {
        // Gimbal base ring.
        for (dx, g, v) in [(-1i16, b'(', 150u8), (0, b'O', 240), (1, b')', 150)] {
            let x = (pivot_x as i16 + dx) as u16;
            if x < right {
                ink(buf, x, pivot_y, g, v, 24);
            }
        }
        // Tonearm shaft swings onto the spinning grooves when playing, parks vertical when idle.
        let arm_len = ph.saturating_sub(6).clamp(3, 8);
        let target_x = if playing {
            platter.x + platter.width.saturating_mul(3) / 4
        } else {
            pivot_x.saturating_sub(1)
        };
        let micro = if playing {
            ((frame % 32) as f32 / 32. * TAU).sin() * 0.25
        } else {
            0.
        };
        for step in 1..=arm_len {
            let y = pivot_y + step;
            if y >= bot - 1 {
                break;
            }
            let frac = f32::from(step) / f32::from(arm_len);
            let x = (f32::from(pivot_x) - frac * f32::from(pivot_x.saturating_sub(target_x))
                + micro)
                .round() as u16;
            if x <= left {
                break;
            }
            let (glyph, fg, bg) = if step == arm_len {
                (b'=', 250, 44) // cartridge headshell
            } else if playing {
                (b'/', 204, 18)
            } else {
                (b'|', 142, 16)
            };
            ink(buf, x, y, glyph, fg, bg);
            if step == arm_len && x > left + 1 {
                ink(buf, x - 1, y, b'*', 255, 28); // stylus tip on the groove
            }
        }
        // Speed strobe indicator dot on lower-right deck.
        let strobe_on = playing && (frame % 8 < 4);
        ink(
            buf,
            right.saturating_sub(2),
            bot.saturating_sub(2),
            if strobe_on { b'*' } else { b'.' },
            if strobe_on { 255 } else { 96 },
            14,
        );
    }
}

/// 3D depth-layered monochrome ASCII audio visualizer / horizon spectrum.
/// Uses live 32-band FFT magnitudes when available, falling back smoothly to a
/// deterministic harmonic wave when no audio tap is active.
pub fn draw_spectrum_3d(
    f: &mut Frame,
    area: Rect,
    frame: usize,
    active: bool,
    loading: bool,
    bands: Option<&[f32; 32]>,
) {
    let area = area.intersection(f.area());
    if area.width < 6 || area.height == 0 {
        return;
    }
    let buf = f.buffer_mut();
    let w = area.width as usize;
    let h = area.height as usize;
    let t = (frame % 4096) as f32 * 0.24;
    let ramp = b" .,:;-~=+*#%@";

    for x in 0..w {
        let nx = x as f32 / w.max(1) as f32;
        let edge_fade = (nx * std::f32::consts::PI).sin().powf(0.45);
        let (front_h, mid_h, back_h) = if active {
            if let Some(fft) = bands {
                // Symmetrical bass-in-center, treble-at-edges stage curve with 3D echo depth.
                let mirror = (nx * 2.0 - 1.0).abs();
                let pos = mirror * 31.0;
                let i0 = (pos.floor() as usize).min(31);
                let i1 = (i0 + 1).min(31);
                let frac = pos - pos.floor();
                let cur = fft[i0] * (1.0 - frac) + fft[i1] * frac;
                let left = fft[i0.saturating_sub(2)];
                let right = fft[(i0 + 2).min(31)];
                let front = (cur * 0.94 + 0.08).clamp(0.08, 1.0);
                let mid = (((left + right) * 0.5) * 0.78 + 0.06).clamp(0.06, 0.92);
                let back = (fft[(i0 + 4).min(31)] * 0.62 + 0.04).clamp(0.04, 0.78);
                (front, mid, back)
            } else {
                let a = (nx * 13. - t * 1.15).sin() * 0.42
                    + (nx * 29. + t * 0.85).cos() * 0.33
                    + (nx * 5. + t * 0.5).sin() * 0.25;
                let b = (nx * 9. + t * 0.72).sin() * 0.5 + (nx * 21. - t * 0.6).cos() * 0.5;
                let c = (nx * 7. - t * 0.42).cos() * 0.55 + (nx * 16. + t * 0.35).sin() * 0.45;
                (
                    ((a.abs() * 0.92 + 0.14) * edge_fade).clamp(0.08, 1.),
                    ((b.abs() * 0.78 + 0.12) * edge_fade).clamp(0.06, 0.9),
                    ((c.abs() * 0.62 + 0.10) * edge_fade).clamp(0.05, 0.75),
                )
            }
        } else if loading {
            let scan = ((frame % 40) as f32 / 40.) * 2. - 1.;
            let pos = if scan < 0. { -scan } else { scan };
            let pulse = (1. - (nx - pos).abs() * 6.).clamp(0., 1.);
            (pulse * 0.72 + 0.08, pulse * 0.42 + 0.05, 0.08)
        } else {
            let rest = 0.10 + 0.04 * (nx * 8.).sin().abs() * edge_fade;
            (rest, rest * 0.6, rest * 0.3)
        };
        for row in 0..h {
            let y = area.y + (h - 1 - row) as u16;
            let level = (row as f32 + 0.5) / h as f32;
            let (glyph, fg, bg) = if level <= front_h {
                let crest = (front_h - level) * h as f32;
                let idx = ((1. - crest.min(1.)) * (ramp.len() - 1) as f32).round() as usize;
                let g = if crest < 0.45 {
                    b'^'
                } else {
                    ramp[idx.clamp(4, ramp.len() - 1)]
                };
                let lum = if active {
                    238 - (row * 10).min(50) as u8
                } else if loading {
                    188
                } else {
                    112
                };
                (g, lum, if active { 26 } else { 14 })
            } else if level <= mid_h {
                (b':', 118, 15)
            } else if level <= back_h {
                (b'.', 68, 10)
            } else {
                continue;
            };
            ink(buf, area.x + x as u16, y, glyph, fg, bg);
        }
    }
}

/// Minimalist 3D monochrome vinyl jacket wireframe for loading or missing album covers.
pub fn draw_sleeve_placeholder(
    f: &mut Frame,
    area: Rect,
    frame: usize,
    loading: bool,
    selected: bool,
) {
    let area = area.intersection(f.area());
    if area.width < 5 || area.height < 3 {
        return;
    }
    let spine = u16::from(area.width >= 9 && area.height >= 4) * 2;
    let heel = u16::from(spine != 0);
    let side_h = (area.height - heel).min(14);
    let side_w = (area.width - spine).min(side_h * 2).max(4);
    let mount = centered(area, side_w + spine, side_h + heel);
    let buf = f.buffer_mut();
    let sweep = ((frame % 36) as i32) - 6;
    let cx = f32::from(side_w) * 0.5;
    let cy = f32::from(side_h) * 0.5;
    let rx = (f32::from(side_w) * 0.34).max(1.);
    let ry = (f32::from(side_h) * 0.34).max(1.);

    for y in 0..side_h {
        for x in 0..side_w {
            let border = x == 0 || y == 0 || x + 1 == side_w || y + 1 == side_h;
            let shimmer = loading && (((x as i32 + y as i32 * 2) - sweep).abs() <= 2);
            let u = (f32::from(x) + 0.5 - cx) / rx;
            let v = (f32::from(y) + 0.5 - cy) / ry;
            let r = (u * u + v * v).sqrt();
            let (g, fg, bg) = if border {
                let c = if (x == 0 || x + 1 == side_w) && (y == 0 || y + 1 == side_h) {
                    b'+'
                } else if y == 0 || y + 1 == side_h {
                    b'-'
                } else {
                    b'|'
                };
                (c, if selected { 210 } else { 108 }, 14)
            } else if (f32::from(x) + 0.5 - cx).abs() <= 0.55
                && (f32::from(y) + 0.5 - cy).abs() <= 0.55
            {
                (b'o', if selected { 235 } else { 155 }, 28)
            } else if (r - 0.85).abs() < 0.18 || (r - 0.52).abs() < 0.14 {
                (
                    tangent(u, v, ry / rx),
                    if shimmer {
                        196
                    } else if selected {
                        134
                    } else {
                        82
                    },
                    18,
                )
            } else if shimmer {
                (b'/', 110, 26)
            } else {
                (b'.', 46, 15)
            };
            ink(buf, mount.x + x, mount.y + y, g, fg, bg);
        }
        if spine != 0 {
            let x = mount.x + side_w;
            ink(
                buf,
                x,
                mount.y + y,
                if y == 0 { b'\\' } else { b'|' },
                if selected { 176 } else { 98 },
                28,
            );
            if y > 0 {
                ink(
                    buf,
                    x + 1,
                    mount.y + y,
                    if y == 1 { b'\\' } else { b':' },
                    68,
                    16,
                );
            }
        }
    }
    if heel != 0 {
        let y = mount.y + side_h;
        for x in 0..=side_w {
            let g = if x == 0 {
                b'\\'
            } else if x == side_w {
                b'/'
            } else {
                b'='
            };
            ink(buf, mount.x + x, y, g, if selected { 114 } else { 72 }, 18);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayImage, Luma};
    use ratatui::{Terminal, backend::TestBackend};

    fn encoded(image: DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut file = Cursor::new(Vec::new());
        image.write_to(&mut file, format).unwrap();
        file.into_inner()
    }

    fn picture(size: u32, format: ImageFormat) -> Cover {
        // A black-on-white diamond. Features cross sampling boundaries, rather
        // than lining up like quadrants or a uniform two-colour test texture.
        let image = GrayImage::from_fn(size, size, |x, y| {
            let radius = x.abs_diff(size / 2) + y.abs_diff(size / 2);
            Luma([if radius < size * 3 / 8 { 16 } else { 236 }])
        });
        decode(&encoded(
            DynamicImage::ImageLuma8(image).into_rgb8().into(),
            format,
        ))
        .unwrap()
    }

    fn render(w: u16, h: u16, draw: impl FnOnce(&mut Frame)) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(draw).unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn cdn_validation_rejects_lookalikes_credentials_and_ports() {
        for bad in [
            "http://i.ytimg.com/a",
            "https://i.ytimg.com.example.com/a",
            "https://another.ytimg.com/a",
            "https://user@i.ytimg.com/a",
            "https://i.ytimg.com:444/a",
            "https://i.ytimg.com@localhost/a",
        ] {
            assert!(thumbnail_url(bad).is_err(), "{bad}");
        }
        assert!(thumbnail_url("https://lh3.googleusercontent.com/path=w544-h544").is_ok());
    }

    #[test]
    fn unknown_length_stream_and_oversized_dimensions_are_rejected() {
        assert!(read_body(std::io::repeat(17), None).is_err());
        let oversized = GrayImage::new(4097, 1);
        assert!(decode(&encoded(oversized.into(), ImageFormat::Png)).is_err());
        let excessive_area = GrayImage::new(2050, 2048);
        assert!(decode(&encoded(excessive_area.into(), ImageFormat::Png)).is_err());
        assert!(decode(b"an HTML error, not a photo").is_err());
    }

    #[test]
    fn decoded_formats_preserve_subject_shape_and_area_tones() {
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
            let art = picture(257, format);
            assert!(art.width <= SAMPLE_SIDE as usize && art.height <= SAMPLE_SIDE as usize);
            assert!(art.sample(4, 4, 9, 9) < 30);
            assert!(art.sample(0, 0, 9, 9) > 220);
            assert!((158..=194).contains(&art.sample(0, 0, 1, 1)));
        }
    }

    #[test]
    fn print_preserves_subject_scale_in_both_terminal_aspects() {
        let art = picture(80, ImageFormat::Png);
        for (w, h) in [(32, 12), (50, 17)] {
            let b = render(w, h, |f| draw_cover(f, f.area(), &art));
            let row = h / 2;
            let dark = |x, y| matches!(b[(x, y)].bg, Color::Rgb(v, _, _) if v < 16);
            let cols = (0..w).filter(|&x| dark(x, row)).count();
            let rows = (0..h).filter(|&y| dark(w / 2 - 1, y)).count();
            assert!(rows > 4 && cols.abs_diff(rows * 2) <= 3);
            let middle = &b[(w / 2 - 1, row)];
            let corner = &b[(w / 2 - 1 - (h - 2), 1)];
            assert_ne!(middle.symbol(), corner.symbol());
            assert!(matches!(corner.bg, Color::Rgb(v, g, b) if v == g && g == b && v > 110));
        }
    }

    #[test]
    fn platter_moves_without_drifting_when_the_transport_is_frozen() {
        let area = Rect::new(4, 2, 32, 12);
        let draw = |frame| render(41, 17, |f| draw_record(f, area, frame));
        let first = draw(8);
        let next = draw(31);
        assert_eq!(first, draw(8));
        assert_eq!(next, draw(31 + 96));
        let mut changed_on_face = 0;
        for y in area.y + 3..area.y + 8 {
            for x in area.x + 4..area.x + 28 {
                if first[(x, y)] != next[(x, y)] {
                    changed_on_face += 1;
                }
            }
        }
        assert!(changed_on_face > 25);
        for y in 0..17 {
            for x in 0..41 {
                if !area.contains((x, y).into()) {
                    assert_eq!(next[(x, y)].symbol(), " ");
                }
            }
        }
    }

    #[test]
    fn narrow_clipped_draws_dont_touch_adjacent_content() {
        let art = picture(9, ImageFormat::Png);
        let buf = render(6, 2, |f| {
            draw_cover(f, Rect::new(0, 0, 1, 1), &art);
            draw_record(f, Rect::new(5, 1, 50, 50), usize::MAX);
            draw_cover(f, Rect::new(9, 7, 12, 12), &art);
        });
        assert_ne!(buf[(0, 0)].symbol(), " ");
        assert_ne!(buf[(5, 1)].symbol(), " ");
        for x in 1..5 {
            assert_eq!(buf[(x, 0)].symbol(), " ");
        }
    }

    #[test]
    fn extended_3d_renderers_stay_monochrome_and_bounded() {
        let art = picture(64, ImageFormat::Png);
        let buf = render(64, 24, |f| {
            draw_logo_3d(f, Rect::new(0, 0, 64, 8), 17);
            draw_sleeve_vinyl_3d_mode(f, Rect::new(0, 8, 32, 12), &art, 23, true, ArtMode::Braille);
            draw_turntable_3d(f, Rect::new(32, 8, 32, 12), 23, true);
            let fft = [0.6f32; 32];
            draw_spectrum_3d(f, Rect::new(0, 20, 40, 4), 23, true, false, Some(&fft));
            draw_sleeve_placeholder(f, Rect::new(40, 20, 24, 4), 23, true, true);
        });
        for cell in &buf.content {
            for color in [cell.fg, cell.bg] {
                if let Color::Rgb(r, g, b) = color {
                    assert_eq!(
                        (r, g),
                        (g, b),
                        "expected pure monochrome, got ({r},{g},{b})"
                    );
                }
            }
        }
        // Tight viewports must never panic.
        let _ = render(8, 3, |f| {
            draw_logo_3d(f, f.area(), 0);
            draw_cover_braille(f, f.area(), &art);
            draw_sleeve_vinyl_3d(f, f.area(), &art, 0, false);
            draw_turntable_3d(f, f.area(), 0, false);
            draw_spectrum_3d(f, f.area(), 0, false, true, None);
            draw_sleeve_placeholder(f, f.area(), 0, false, false);
        });
    }
}
