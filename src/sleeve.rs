use std::{
    cell::RefCell,
    f32::consts::{PI, TAU},
    io::{Cursor, Read},
};

use crate::state::ArtMode;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Limits};
use ratatui::{Frame, buffer::Buffer, layout::Rect, style::Color};
use reqwest::{Url, blocking::Client};

const BODY_LIMIT: usize = 4 * 1024 * 1024;
const PIXEL_LIMIT: u64 = 4 * 1024 * 1024;
const SAMPLE_SIDE: u32 = 240;

#[derive(Debug, Clone, Copy)]
struct CachedCell {
    ch: char,
    fg: u8,
    bg: u8,
}

#[derive(Debug)]
struct CachedCover {
    kind: u8,
    w: u16,
    h: u16,
    cells: Box<[CachedCell]>,
}

/// Area-sampling integral table of the actual photograph plus adaptive contrast
/// bounds (`lo`..`hi` percentiles) and a 1-slot pre-rendered cell cache so steady
/// frames blit covers in microseconds with zero per-frame allocations.
#[derive(Debug)]
pub struct Cover {
    width: usize,
    height: usize,
    aspect: f32,
    lo: u8,
    hi: u8,
    sums: Box<[u32]>,
    cache: RefCell<Option<CachedCover>>,
}

/// Interactive pose for the 3D vinyl record, turntable, and cassette deck.
#[derive(Debug, Clone, Copy, Default)]
pub struct VinylPose {
    /// Continuous spin angle in radians (auto-rotation + manual spin + click kick).
    pub angle: f32,
    /// Free 2D pull offset (in terminal cells) when grabbed out of the album jacket.
    pub pull_x: f32,
    pub pull_y: f32,
    /// Smooth 0.0..1.0 hover/focus intensity.
    pub hover: f32,
    /// Optional cursor-driven anisotropic specular beam angle.
    pub light_angle: Option<f32>,
    /// True while the user is actively holding/dragging the vinyl or cassette.
    pub grabbed: bool,
    /// Track progress (0.0..1.0) — drives tonearm position & cassette tape spools.
    pub progress: f32,
    /// Subtle live audio energy (0.0..1.0) for reactive shine.
    pub energy: f32,
}

/// Live screen-space geometry of the interactive vinyl or cassette reels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DiscHit {
    pub bounds: Rect,
    pub cx: f32,
    pub cy: f32,
    pub cx2: Option<f32>,
    /// True when the vinyl emerges from a 3D jacket and can be pulled out freely.
    pub pullable: bool,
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
/// (`Policy::none()`) and bounded connection/request timeouts.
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

/// Detect symmetric uniform black horizontal letterbox bars (e.g. YouTube 4:3
/// `hqdefault.jpg` thumbnails wrapping 16:9 content) so the photo fills the sleeve.
fn letterbox_bounds(luma: &[u8], w: usize, h: usize) -> (usize, usize) {
    let aspect = w as f32 / h.max(1) as f32;
    if w < 80 || h < 64 || !(1.20..=1.45).contains(&aspect) {
        return (0, h);
    }
    let is_bar = |y: usize| -> bool {
        let row = &luma[y * w..(y + 1) * w];
        let mut sum = 0u32;
        let mut max_v = 0u8;
        for &v in row {
            sum += u32::from(v);
            if v > max_v {
                max_v = v;
            }
        }
        sum / w as u32 <= 8 && max_v <= 22
    };
    let mut top = 0usize;
    while top < h / 4 && is_bar(top) {
        top += 1;
    }
    let mut bot = 0usize;
    while bot < h / 4 && is_bar(h - 1 - bot) {
        bot += 1;
    }
    let min_bar = (h * 7) / 100;
    if top >= min_bar
        && bot >= min_bar
        && top.abs_diff(bot) <= h / 12
        && h - top - bot >= h * 55 / 100
    {
        (top, h - bot)
    } else {
        (0, h)
    }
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
    let (orig_w, orig_h) = decoder.dimensions();
    if orig_w == 0 || orig_h == 0 || u64::from(orig_w) * u64::from(orig_h) > PIXEL_LIMIT {
        return Err("Artwork dimensions exceed the thumbnail limit".into());
    }
    let image =
        DynamicImage::from_decoder(decoder).map_err(|_| "Could not decode artwork".to_owned())?;
    let image = if orig_w.max(orig_h) > SAMPLE_SIDE {
        image.thumbnail(SAMPLE_SIDE, SAMPLE_SIDE)
    } else {
        image
    };
    let (w, raw_h) = (image.width() as usize, image.height() as usize);
    let mut gray = vec![0u8; w * raw_h];
    for y in 0..raw_h {
        for x in 0..w {
            let [r, g, b, a] = image.get_pixel(x as u32, y as u32).0.map(u32::from);
            let luma = (54 * r + 183 * g + 19 * b + 128) >> 8;
            gray[y * w + x] = ((luma * a + 127) / 255) as u8;
        }
    }
    let (y0, y1) = letterbox_bounds(&gray, w, raw_h);
    let h = (y1 - y0).max(1);
    let aspect = if y0 == 0 && y1 == raw_h {
        orig_w as f32 / orig_h as f32
    } else {
        w as f32 / h as f32
    };

    let stride = w + 1;
    let mut sums = vec![0u32; stride * (h + 1)];
    let mut hist = [0u32; 256];
    for y in 0..h {
        let mut row = 0u32;
        for x in 0..w {
            let v = gray[(y0 + y) * w + x];
            hist[usize::from(v)] += 1;
            row += u32::from(v);
            let at = (y + 1) * stride + x + 1;
            sums[at] = sums[at - stride] + row;
        }
    }

    // 2nd..98th percentile contrast stretch bounds (guarded against flat images).
    let total = (w * h) as u32;
    let low_cut = total / 50;
    let high_cut = total.saturating_sub(total / 50);
    let mut acc = 0u32;
    let mut lo = 0u8;
    let mut hi = 255u8;
    let mut found_lo = false;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if !found_lo && acc >= low_cut {
            lo = v as u8;
            found_lo = true;
        }
        if acc >= high_cut {
            hi = v as u8;
            break;
        }
    }
    if hi.saturating_sub(lo) < 36 {
        lo = 0;
        hi = 255;
    }

    Ok(Cover {
        width: w,
        height: h,
        aspect,
        lo,
        hi,
        sums: sums.into_boxed_slice(),
        cache: RefCell::new(None),
    })
}

impl Cover {
    fn sample(&self, x: usize, y: usize, cols: usize, rows: usize) -> u8 {
        let left = x * self.width / cols.max(1);
        let right = ((x + 1) * self.width / cols.max(1))
            .max(left + 1)
            .min(self.width);
        let top = y * self.height / rows.max(1);
        let bottom = ((y + 1) * self.height / rows.max(1))
            .max(top + 1)
            .min(self.height);
        let stride = self.width + 1;
        let lower = self.sums[bottom * stride + right] - self.sums[bottom * stride + left];
        let upper = self.sums[top * stride + right] - self.sums[top * stride + left];
        ((lower - upper) / ((bottom - top) * (right - left)).max(1) as u32) as u8
    }

    /// Percentile-stretched + gentle S-curve monochrome tone for dramatic clarity.
    fn tone(&self, raw: u8) -> f32 {
        let span = f32::from(self.hi.saturating_sub(self.lo).max(1));
        let t = ((f32::from(raw) - f32::from(self.lo)) / span).clamp(0.0, 1.0);
        // Subtle silver-gelatin S-curve: deepens blacks, keeps crisp bright highlights.
        let s = t * t * (3.0 - 2.0 * t);
        (t * 0.62 + s * 0.38).clamp(0.0, 1.0)
    }

    /// Produce a contrast-stretched + gently unsharp-masked grayscale buffer at `cols x rows`.
    fn crisp_grid(&self, cols: usize, rows: usize) -> Vec<u8> {
        let mut base = vec![0.0f32; cols * rows];
        for y in 0..rows {
            for x in 0..cols {
                base[y * cols + x] = self.tone(self.sample(x, y, cols, rows));
            }
        }
        let mut out = vec![0u8; cols * rows];
        for y in 0..rows {
            let ym = y.saturating_sub(1);
            let yp = (y + 1).min(rows - 1);
            for x in 0..cols {
                let xm = x.saturating_sub(1);
                let xp = (x + 1).min(cols - 1);
                let c = base[y * cols + x];
                let blur = (base[ym * cols + x]
                    + base[yp * cols + x]
                    + base[y * cols + xm]
                    + base[y * cols + xp])
                    * 0.25;
                let sharp = (c + (c - blur) * 0.48).clamp(0.0, 1.0);
                out[y * cols + x] = (sharp * 255.0).round() as u8;
            }
        }
        out
    }

    fn blit_cached(
        &self,
        buf: &mut Buffer,
        mount: Rect,
        kind: u8,
        w: u16,
        h: u16,
        build: impl FnOnce() -> Box<[CachedCell]>,
    ) {
        let mut slot = self.cache.borrow_mut();
        let hit = slot
            .as_ref()
            .is_some_and(|c| c.kind == kind && c.w == w && c.h == h);
        if !hit {
            *slot = Some(CachedCover {
                kind,
                w,
                h,
                cells: build(),
            });
        }
        let Some(cached) = slot.as_ref() else {
            return;
        };
        let wu = usize::from(w);
        for y in 0..usize::from(h) {
            let row = &cached.cells[y * wu..(y + 1) * wu];
            let py = mount.y + y as u16;
            for (x, cell) in row.iter().enumerate() {
                buf[(mount.x + x as u16, py)]
                    .set_char(cell.ch)
                    .set_fg(grey(cell.fg))
                    .set_bg(grey(cell.bg));
            }
        }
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
        area.x + (area.width.saturating_sub(width)) / 2,
        area.y + (area.height.saturating_sub(height)) / 2,
        width.min(area.width),
        height.min(area.height),
    )
}

fn fit_sleeve(area: Rect, aspect: f32) -> (u16, u16, u16, u16, Rect) {
    let spine = if area.width >= 9 && area.height >= 4 {
        2
    } else {
        0
    };
    let heel = u16::from(spine != 0);
    let max_w = (area.width - spine).min(144);
    let max_h = (area.height - heel).min(72);
    let cell_aspect = aspect * 2.0;
    let w = max_w.min((f32::from(max_h) * cell_aspect).round().max(1.0) as u16);
    let h = max_h.min((f32::from(max_w) / cell_aspect).round().max(1.0) as u16);
    let mount = centered(area, w + spine, h + heel);
    (w, h, spine, heel, mount)
}

fn draw_jacket_edges(buf: &mut Buffer, mount: Rect, w: u16, h: u16, spine: u16, heel: u16) {
    if spine != 0 {
        let x = mount.x + w;
        for y in 0..h {
            let depth = (u32::from(y) * 44 / u32::from(h).max(1)) as u8;
            // Bright crisp cardboard lip + inner vinyl pocket shadow.
            ink(
                buf,
                x,
                mount.y + y,
                if y == 0 { b'\\' } else { b'|' },
                210 - depth,
                56 - depth.min(48),
            );
            if y > 0 {
                ink(
                    buf,
                    x + 1,
                    mount.y + y,
                    if y == 1 { b'\\' } else { b':' },
                    92 - depth.min(60),
                    18,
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
                (134 - 54 * u32::from(x) / u32::from(w).max(1)) as u8,
                22,
            );
        }
    }
}

/// Classic area-sampled grayscale ASCII album cover inside a 3D cardboard sleeve.
#[cfg(test)]
pub fn draw_cover(f: &mut Frame, area: Rect, cover: &Cover) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    let (w, h, spine, heel, mount) = fit_sleeve(area, cover.aspect);
    let buf = f.buffer_mut();
    const DENSITY: &[u8] =
        b" .'`^\",:;Il!i><~+_-?][}{1)(|/tfjrxnuvczXYUJCLQ0OZmwqpdbkhao*#MW&8%B@$";
    for y in 0..h {
        for x in 0..w {
            let v = u32::from(cover.sample(x.into(), y.into(), w.into(), h.into()));
            let glyph = DENSITY[v as usize * (DENSITY.len() - 1) / 255];
            let stock = (v * v * 165 / (255 * 255)) as u8;
            let pigment = (70 + v * 185 / 255) as u8;
            ink(buf, mount.x + x, mount.y + y, glyph, pigment, stock);
        }
    }
    draw_jacket_edges(buf, mount, w, h, spine, heel);
}

/// Edge-aware high-detail monochrome ASCII cover with contrast stretch, unsharp
/// sharpening, and local gradient strokes (`/ \ | -`) along strong contours.
pub fn draw_cover_ascii_hd(f: &mut Frame, area: Rect, cover: &Cover) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    let (w, h, spine, heel, mount) = fit_sleeve(area, cover.aspect);
    let (wu, hu) = (usize::from(w), usize::from(h));
    let buf = f.buffer_mut();
    cover.blit_cached(buf, mount, 2, w, h, || {
        let grid = cover.crisp_grid(wu, hu);
        const RAMP: &[u8] = b" .'`^,:;i!l+~_-?][1)(|tfjrxnvuXYUCLQ0OZmwpqbkha*#MW&8%B@$";
        let mut cells = Vec::with_capacity(wu * hu);
        for y in 0..hu {
            let ym = y.saturating_sub(1);
            let yp = (y + 1).min(hu - 1);
            for x in 0..wu {
                let xm = x.saturating_sub(1);
                let xp = (x + 1).min(wu - 1);
                let v = i32::from(grid[y * wu + x]);
                let gx = i32::from(grid[y * wu + xp]) - i32::from(grid[y * wu + xm]);
                let gy = i32::from(grid[yp * wu + x]) - i32::from(grid[ym * wu + x]);
                let edge = gx * gx + gy * gy;
                let glyph = if edge > 9000 && wu >= 12 && hu >= 6 {
                    let ax = gx.abs();
                    let ay = gy.abs();
                    if ax > ay * 2 {
                        b'|'
                    } else if ay > ax * 2 {
                        b'-'
                    } else if gx * gy > 0 {
                        b'/'
                    } else {
                        b'\\'
                    }
                } else {
                    RAMP[v as usize * (RAMP.len() - 1) / 255]
                };
                let vu = v as u32;
                let stock = (vu * vu * 185 / (255 * 255)) as u8;
                let pigment = (68 + vu * 187 / 255).min(255) as u8;
                cells.push(CachedCell {
                    ch: char::from(glyph),
                    fg: pigment,
                    bg: stock,
                });
            }
        }
        cells.into_boxed_slice()
    });
    draw_jacket_edges(buf, mount, w, h, spine, heel);
}

/// Square-pixel High-Definition monochrome cover using Unicode upper half-blocks
/// (`▀`) for 2x vertical pixel density (independent 24-bit top/bottom luma per cell)
/// with adaptive darkroom contrast stretching and unsharp-mask edge clarity.
pub fn draw_cover_hd(f: &mut Frame, area: Rect, cover: &Cover) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    let (w, h, spine, heel, mount) = fit_sleeve(area, cover.aspect);
    let (wu, hu) = (usize::from(w), usize::from(h));
    let buf = f.buffer_mut();
    cover.blit_cached(buf, mount, 0, w, h, || {
        let grid = cover.crisp_grid(wu, hu * 2);
        let mut cells = Vec::with_capacity(wu * hu);
        for y in 0..hu {
            let top_row = (y * 2) * wu;
            let bot_row = (y * 2 + 1) * wu;
            for x in 0..wu {
                let mut top = grid[top_row + x];
                let mut bot = grid[bot_row + x];
                // Keep rich obsidian shadow floor so dark sleeves stay distinct from canvas.
                top = 10 + ((u16::from(top) * 245) / 255) as u8;
                bot = 10 + ((u16::from(bot) * 245) / 255) as u8;
                // Subtle crisp white studio rim light along the very top-left jacket bevel.
                if y == 0 {
                    top = top.saturating_add(16);
                }
                if x == 0 {
                    top = top.saturating_add(10);
                    bot = bot.saturating_add(10);
                }
                cells.push(CachedCell {
                    ch: '▀',
                    fg: top,
                    bg: bot,
                });
            }
        }
        cells.into_boxed_slice()
    });
    draw_jacket_edges(buf, mount, w, h, spine, heel);
}

/// High-resolution monochrome Braille (2x4 = 8 subpixels per cell) inside a 3D
/// cardboard sleeve using true Floyd-Steinberg error-diffusion dithering for
/// smooth photographic stipple instead of coarse repeating grids.
pub fn draw_cover_braille(f: &mut Frame, area: Rect, cover: &Cover) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    let (w, h, spine, heel, mount) = fit_sleeve(area, cover.aspect);
    let (wu, hu) = (usize::from(w), usize::from(h));
    let buf = f.buffer_mut();
    cover.blit_cached(buf, mount, 1, w, h, || {
        let sub_w = wu * 2;
        let sub_h = hu * 4;
        let crisp = cover.crisp_grid(sub_w, sub_h);
        let mut err: Vec<f32> = crisp.iter().map(|&v| f32::from(v)).collect();
        let mut bits = vec![false; sub_w * sub_h];

        // Serpentine Floyd-Steinberg diffusion minimizes directional banding artifacts.
        for sy in 0..sub_h {
            let rev = sy & 1 == 1;
            for step in 0..sub_w {
                let sx = if rev { sub_w - 1 - step } else { step };
                let idx = sy * sub_w + sx;
                let old = err[idx].clamp(0.0, 255.0);
                let on = old >= 118.0;
                bits[idx] = on;
                let quant_err = old - if on { 255.0 } else { 0.0 };
                let dir: isize = if rev { -1 } else { 1 };
                let nx = sx as isize + dir;
                if nx >= 0 && (nx as usize) < sub_w {
                    err[sy * sub_w + nx as usize] += quant_err * (7.0 / 16.0);
                }
                if sy + 1 < sub_h {
                    let bx = sx as isize - dir;
                    if bx >= 0 && (bx as usize) < sub_w {
                        err[(sy + 1) * sub_w + bx as usize] += quant_err * (3.0 / 16.0);
                    }
                    err[(sy + 1) * sub_w + sx] += quant_err * (5.0 / 16.0);
                    if nx >= 0 && (nx as usize) < sub_w {
                        err[(sy + 1) * sub_w + nx as usize] += quant_err * (1.0 / 16.0);
                    }
                }
            }
        }

        const DOTS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
        let mut cells = Vec::with_capacity(wu * hu);
        for y in 0..hu {
            for x in 0..wu {
                let mut mask = 0u8;
                let mut sum = 0u32;
                let mut max_v = 0u32;
                for (dy, dot_row) in DOTS.iter().enumerate() {
                    for (dx, &bit) in dot_row.iter().enumerate() {
                        let sx = x * 2 + dx;
                        let sy = y * 4 + dy;
                        let idx = sy * sub_w + sx;
                        let v = u32::from(crisp[idx]);
                        sum += v;
                        if v > max_v {
                            max_v = v;
                        }
                        if bits[idx] {
                            mask |= bit;
                        }
                    }
                }
                let avg = sum / 8;
                let ch = char::from_u32(0x2800 + u32::from(mask)).unwrap_or(' ');
                let bg = (10 + avg * avg * 112 / (255 * 255)) as u8;
                let fg = (105 + max_v * 150 / 255).min(255) as u8;
                cells.push(CachedCell { ch, fg, bg });
            }
        }
        cells.into_boxed_slice()
    });
    draw_jacket_edges(buf, mount, w, h, spine, heel);
}

pub fn draw_cover_mode(f: &mut Frame, area: Rect, cover: &Cover, mode: ArtMode) {
    match mode {
        ArtMode::Hd | ArtMode::Cassette | ArtMode::Turntable => draw_cover_hd(f, area, cover),
        ArtMode::Braille => draw_cover_braille(f, area, cover),
        ArtMode::Ascii => draw_cover_ascii_hd(f, area, cover),
    }
}

// Projected circular groove's local tangent in terminal-cell coordinates.
fn tangent(u: f32, v: f32, squash: f32) -> u8 {
    let dx = v.abs();
    let dy = u.abs() * squash;
    if dy < dx * 0.36 {
        b'-'
    } else if dx < dy * 0.42 {
        b'|'
    } else if u * v > 0.0 {
        b'/'
    } else {
        b'\\'
    }
}

/// Render a circular front-facing 3D vinyl record centered at `(cx, cy)` with radii
/// `(rx, ry)`, clipped cleanly inside `clip`. Supports sub-frame rotation angles,
/// cursor-tracking specular highlights, subtle cast shadow when lifted, and hover glow.
#[allow(clippy::too_many_arguments)]
fn paint_vinyl_disc(
    buf: &mut Buffer,
    clip: Rect,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    pose: VinylPose,
    cast_shadow: bool,
) -> Rect {
    let (spin_y, spin_x) = pose.angle.sin_cos();
    let light_rad = pose.light_angle.unwrap_or_else(|| 0.68 + spin_y * 0.30);
    let (light_y, light_x) = light_rad.sin_cos();
    let turns = (ry * 1.15).clamp(3.5, 11.0);
    let hover_boost = pose.hover * 26.0 + pose.energy * 16.0;

    let min_x = (cx - rx - 1.0).floor().max(f32::from(clip.x)) as u16;
    let max_x = (cx + rx + 2.0).ceil().min(f32::from(clip.right())) as u16;
    let min_y = (cy - ry - 1.0).floor().max(f32::from(clip.y)) as u16;
    let max_y = (cy + ry + 2.0).ceil().min(f32::from(clip.bottom())) as u16;

    if cast_shadow {
        let s_max_x = (cx + rx + 3.5).ceil().min(f32::from(clip.right())) as u16;
        let s_max_y = (cy + ry + 2.5).ceil().min(f32::from(clip.bottom())) as u16;
        for y in min_y..s_max_y {
            let sv = (f32::from(y) + 0.5 - (cy + 0.85)) / ry;
            for x in min_x..s_max_x {
                let su = (f32::from(x) + 0.5 - (cx + 1.8)) / rx;
                if su * su + sv * sv <= 1.03 {
                    let cell = &mut buf[(x, y)];
                    if let Color::Rgb(r, _, _) = cell.bg {
                        cell.set_bg(grey(r / 3));
                    }
                    if let Color::Rgb(r, _, _) = cell.fg {
                        cell.set_fg(grey(r / 2));
                    }
                }
            }
        }
    }

    let mut hit_x0 = u16::MAX;
    let mut hit_y0 = u16::MAX;
    let mut hit_x1 = 0u16;
    let mut hit_y1 = 0u16;

    for y in min_y..max_y {
        let v = (f32::from(y) + 0.5 - cy) / ry;
        for x in min_x..max_x {
            let u = (f32::from(x) + 0.5 - cx) / rx;
            let r2 = u * u + v * v;
            if r2 > 1.0 {
                continue;
            }
            hit_x0 = hit_x0.min(x);
            hit_y0 = hit_y0.min(y);
            hit_x1 = hit_x1.max(x + 1);
            hit_y1 = hit_y1.max(y + 1);

            let r = r2.sqrt().max(0.001);
            let local_x = u * spin_x + v * spin_y;
            let local_y = v * spin_x - u * spin_y;
            let tan = tangent(u, v, ry / rx);

            let (glyph, front, back) = if (f32::from(x) + 0.5 - cx).abs() <= 0.58
                && (f32::from(y) + 0.5 - cy).abs() <= 0.52
            {
                (b'o', 255, 8) // punched center spindle hole
            } else if r < 0.34 {
                // Rotating high-contrast two-tone paper center label with index dot & rules.
                let stock = if local_y < -0.04 { 202 } else { 138 };
                let marker = (local_x - 0.16).abs() < 0.06 && (local_y + 0.15).abs() < 0.06;
                let rules = (local_y - 0.09).abs() < 0.036 || (local_y + 0.19).abs() < 0.03;
                if marker {
                    (b'@', 22, 238)
                } else if rules {
                    (b'=', 42, stock)
                } else if local_x > 0.10 {
                    (b':', 82, stock)
                } else {
                    (b'.', 238, stock)
                }
            } else {
                let beam = ((u * light_x + v * light_y) / r).abs().min(1.0);
                let light = beam.powi(6);
                // Secondary perpendicular studio reflection for true satin vinyl sheen.
                let beam2 = ((u * -light_y + v * light_x) / r).abs().min(1.0);
                let sheen = beam2.powi(10) * 0.42;
                let glint = (light + sheen).min(1.0);
                let groove = ((r + 0.020 * local_x) * turns).fract();
                let band = (r - 0.57).abs() < 0.018 || (r - 0.79).abs() < 0.016;
                if r > 0.935 {
                    let rim_fg = (158.0 + glint * 92.0 + hover_boost).min(255.0) as u8;
                    (tan, rim_fg, if pose.grabbed { 64 } else { 42 })
                } else if r < 0.39 || band {
                    (tan, (64.0 + glint * 124.0).min(255.0) as u8, 12)
                } else if groove < 0.36 {
                    (
                        tan,
                        (104.0 + glint * 128.0 + hover_boost * 0.6).min(255.0) as u8,
                        (16.0 + glint * 54.0).min(110.0) as u8,
                    )
                } else {
                    let g = if glint > 0.52 { b':' } else { b'.' };
                    (
                        g,
                        (58.0 + glint * 116.0 + hover_boost * 0.4).min(255.0) as u8,
                        (12.0 + glint * 44.0).min(96.0) as u8,
                    )
                }
            };
            ink(buf, x, y, glyph, front, back);
        }
    }

    if hit_x0 < hit_x1 && hit_y0 < hit_y1 {
        Rect::new(hit_x0, hit_y0, hit_x1 - hit_x0, hit_y1 - hit_y0)
    } else {
        Rect::default()
    }
}

/// Render interactive 3D album sleeve + grabbable/pullable/spinnable vinyl record,
/// OR full 3D Cassette / 3D Turntable depending on `mode`.
/// `free_bounds` lets a grabbed vinyl float outside the tight artwork box before
/// springing elastically back into the album jacket on release!
pub fn draw_stage_art_interactive(
    f: &mut Frame,
    area: Rect,
    free_bounds: Rect,
    cover: Option<&Cover>,
    mode: ArtMode,
    pose: VinylPose,
    title: &str,
) -> DiscHit {
    let area = area.intersection(f.area());
    let free = free_bounds.intersection(f.area());
    if area.is_empty() {
        return DiscHit::default();
    }
    match mode {
        ArtMode::Cassette => return draw_cassette_3d(f, area, pose, title),
        ArtMode::Turntable => return draw_turntable_interactive(f, area, pose),
        _ => (),
    }
    let Some(cover) = cover else {
        return draw_turntable_interactive(f, area, pose);
    };
    if area.width < 22 || area.height < 7 {
        draw_cover_mode(f, area, cover, mode);
        return DiscHit {
            bounds: area,
            cx: f32::from(area.x) + f32::from(area.width) * 0.5,
            cy: f32::from(area.y) + f32::from(area.height) * 0.5,
            cx2: None,
            pullable: false,
        };
    }

    let spine: u16 = 2;
    let heel: u16 = 1;
    let base_peek = (area.width / 4).clamp(6, 14);
    let max_w = area.width.saturating_sub(spine + base_peek).min(120);
    let max_h = area.height.saturating_sub(heel).min(60);
    let cell_aspect = cover.aspect * 2.0;
    let w = max_w.min((f32::from(max_h) * cell_aspect).round().max(1.0) as u16);
    let h = max_h.min((f32::from(max_w) / cell_aspect).round().max(1.0) as u16);
    let total_w = (w + spine + base_peek).min(area.width);
    let total_h = (h + heel).min(area.height);
    let stage = centered(area, total_w, total_h);
    let sleeve_rect = Rect::new(stage.x, stage.y, w + spine, h + heel);

    // Subtle inviting glide when hovering, plus full 2D cursor offset when grabbed!
    let hover_slide = pose.hover * 2.0;
    let ry = (f32::from(h) * 0.47).max(2.6);
    let rx = (ry * 1.98).max(5.0);
    let rest_cx = f32::from(stage.x + w) + f32::from(base_peek) - rx * 0.84;
    let rest_cy = f32::from(stage.y) + f32::from(h) * 0.5;
    let cx = rest_cx + hover_slide + pose.pull_x;
    let cy = rest_cy + pose.pull_y;

    let pulled_free = pose.pull_x.hypot(pose.pull_y) > 4.5 || pose.pull_y.abs() > 2.2;

    if pulled_free {
        // Draw jacket behind, then full lifted 3D vinyl floating in front with drop shadow!
        draw_cover_mode(f, sleeve_rect, cover, mode);
        let bounds = paint_vinyl_disc(f.buffer_mut(), free, cx, cy, rx, ry, pose, true);
        DiscHit {
            bounds,
            cx,
            cy,
            cx2: None,
            pullable: true,
        }
    } else {
        // Draw vinyl emerging smoothly from behind the right opening of the 3D jacket.
        let clip = Rect::new(
            stage.x + w,
            free.y,
            free.right().saturating_sub(stage.x + w),
            free.height,
        );
        let bounds = paint_vinyl_disc(f.buffer_mut(), clip, cx, cy, rx, ry, pose, false);
        draw_cover_mode(f, sleeve_rect, cover, mode);
        DiscHit {
            bounds,
            cx,
            cy,
            cx2: None,
            pullable: true,
        }
    }
}

/// Sculpted 3D ASCII Analog Compact Cassette with dual rotating spoked hubs and
/// real-time tape spool radius driven by `pose.progress` (left shrinks as right fills!).
pub fn draw_cassette_3d(f: &mut Frame, area: Rect, pose: VinylPose, title: &str) -> DiscHit {
    let area = area.intersection(f.area());
    if area.width < 26 || area.height < 10 {
        return draw_turntable_interactive(f, area, pose);
    }
    let cw = area.width.min(54);
    let ch = area.height.min(18);
    let shell_w = cw.saturating_sub(2);
    let shell_h = ch.saturating_sub(1);
    let stage = centered(area, cw, ch);
    let x0 = stage.x;
    let y0 = stage.y;
    let x1 = x0 + shell_w - 1;
    let y1 = y0 + shell_h - 1;
    let buf = f.buffer_mut();
    let glow = (pose.hover * 34.0) as u8;

    // 1. Matte darkroom cassette body + 3D beveled right wall & bottom lip.
    for y in y0..=y1 {
        for x in x0..=x1 {
            let corner = (x == x0 || x == x1) && (y == y0 || y == y1);
            let (g, fg, bg) = if corner {
                (b'+', 196u8.saturating_add(glow), 20)
            } else if y == y0 {
                (b'=', 190u8.saturating_add(glow), 22)
            } else if y == y1 {
                (b'-', 102, 16)
            } else if x == x0 {
                (b'|', 172u8.saturating_add(glow), 20)
            } else if x == x1 {
                (b'|', 96, 14)
            } else if (x == x0 + 1 || x == x1 - 1) && (y == y0 + 1 || y == y1 - 1) {
                (b'o', 148, 22) // corner machine screws
            } else {
                let rib = if y == y0 + 2 || y == y1 - 2 {
                    b'-'
                } else {
                    b' '
                };
                (rib, 38, 17)
            };
            ink(buf, x, y, g, fg, bg);
        }
        // 3D oblique right side depth extrusion.
        if x1 + 1 < stage.right() {
            let g = if y == y0 { b'\\' } else { b'|' };
            ink(buf, x1 + 1, y, g, 118, 28);
        }
        if x1 + 2 < stage.right() && y > y0 {
            let g = if y == y0 + 1 { b'\\' } else { b':' };
            ink(buf, x1 + 2, y, g, 58, 14);
        }
    }
    if y1 + 1 < stage.bottom() {
        for x in x0..=x1 + 1 {
            if x >= stage.right() {
                break;
            }
            let g = if x == x0 {
                b'\\'
            } else if x == x1 + 1 {
                b'/'
            } else {
                b'='
            };
            ink(buf, x, y1 + 1, g, 84, 14);
        }
    }

    // 2. Printed monochrome paper label sticker on the upper half.
    let lx0 = x0 + 3;
    let lx1 = x1.saturating_sub(3);
    let label_h = if shell_h >= 16 { 4 } else { 3 };
    let ly0 = y0 + 1;
    let ly1 = (ly0 + label_h - 1).min(y1.saturating_sub(5));
    for y in ly0..=ly1 {
        for x in lx0..=lx1 {
            let (g, fg, bg) = if y == ly0 {
                (b'_', 95, 212)
            } else if y == ly1 {
                (b'=', 68, 168)
            } else {
                (b' ', 28, 202)
            };
            ink(buf, x, y, g, fg, bg);
        }
    }
    // Print `A` badge & crisp truncated track title onto the cassette paper label.
    if ly0 + 1 <= ly1 && lx1 > lx0 + 8 {
        let row_y = ly0 + 1;
        for (i, ch) in b"A ".iter().enumerate() {
            ink(buf, lx0 + 1 + i as u16, row_y, *ch, 245, 24);
        }
        let clean_title = if title.is_empty() {
            "RELOC TAPE"
        } else {
            title
        };
        let avail = (lx1 - lx0).saturating_sub(5) as usize;
        for (i, ch) in clean_title
            .chars()
            .filter(|c| c.is_ascii())
            .take(avail)
            .enumerate()
        {
            ink(buf, lx0 + 4 + i as u16, row_y, ch as u8, 20, 202);
        }
    }

    // 3. Recessed magnetic-tape window with two spinning spoked reels & live spool sizes.
    let wy0 = ly1 + 1;
    let wy1 = y1.saturating_sub(3).max(wy0 + 2);
    let wx0 = x0 + 4;
    let wx1 = x1.saturating_sub(4);
    let win = Rect::new(
        wx0,
        wy0,
        wx1.saturating_sub(wx0) + 1,
        wy1.saturating_sub(wy0) + 1,
    );
    for y in win.y..win.bottom() {
        for x in win.x..win.right() {
            let edge = x == win.x || x + 1 == win.right() || y == win.y || y + 1 == win.bottom();
            ink(
                buf,
                x,
                y,
                if edge { b':' } else { b' ' },
                if edge { 112u8.saturating_add(glow) } else { 32 },
                9,
            );
        }
    }

    let r_cy = f32::from(win.y) + f32::from(win.height) * 0.5;
    let r_lx = f32::from(win.x) + f32::from(win.width) * 0.27;
    let r_rx = f32::from(win.x) + f32::from(win.width) * 0.73;
    let p = pose.progress.clamp(0.0, 1.0);
    let inner_h = f32::from(win.height.saturating_sub(2).max(2));
    let max_spool = (inner_h * 0.52).max(2.0);
    // Left reel shrinks as tape winds onto right reel!
    let left_spool_r = max_spool * (0.54 + (1.0 - p) * 0.46);
    let right_spool_r = max_spool * (0.54 + p * 0.46);
    let hub_r = (max_spool * 0.42).max(1.05);
    let spoke_idx = ((pose.angle / (TAU / 8.0)).rem_euclid(4.0)) as usize;
    let spoke_chars = [b'|', b'/', b'-', b'\\'];

    for (rcx, spool_r, phase_mul) in [(r_lx, left_spool_r, 1.0f32), (r_rx, right_spool_r, 1.15f32)]
    {
        let srx = spool_r * 2.05;
        let sry = spool_r;
        let (sy, sx) = (pose.angle * phase_mul).sin_cos();
        for y in (win.y + 1)..win.bottom().saturating_sub(1) {
            let dy = f32::from(y) + 0.5 - r_cy;
            for x in (win.x + 1)..win.right().saturating_sub(1) {
                let dx = f32::from(x) + 0.5 - rcx;
                let u = dx / srx;
                let v = dy / sry;
                let d = (u * u + v * v).sqrt();
                if d > 1.0 {
                    continue;
                }
                let hub_frac = hub_r / spool_r;
                let (g, fg, bg) = if dx.abs() <= 0.65 && dy.abs() <= 0.55 {
                    (spoke_chars[spoke_idx], 255, 22)
                } else if d < hub_frac {
                    // Rotating teeth on the white cassette reel hub.
                    let ang = (dy * sx - dx * 0.5 * sy).atan2(dx * 0.5 * sx + dy * sy);
                    let tooth = ((ang * 6.0 / TAU).rem_euclid(1.0)) < 0.42;
                    (
                        if tooth { b'#' } else { b'o' },
                        if tooth { 250 } else { 155 },
                        44,
                    )
                } else {
                    // Wound dark oxide magnetic tape bands.
                    let tan = tangent(u, v, sry / srx);
                    let ring = (d * 5.0).fract() < 0.45;
                    (
                        tan,
                        if ring {
                            114u8.saturating_add(glow / 2)
                        } else {
                            66
                        },
                        18,
                    )
                };
                ink(buf, x, y, g, fg, bg);
            }
        }
    }

    // Center tick gauge between the two tape reels.
    let mid_x = win.x + win.width / 2;
    let mid_y = win.y + win.height / 2;
    if win.width >= 18 && mid_x > win.x + 4 && mid_x + 4 < win.right() {
        for (i, ch) in b"|=|".iter().enumerate() {
            ink(buf, mid_x - 1 + i as u16, mid_y, *ch, 108, 12);
        }
    }

    // 4. Authentic bottom trapezoidal tape-head bridge cutout.
    let bx0 = x0 + shell_w / 5;
    let bx1 = x1.saturating_sub(shell_w / 5);
    if y1 >= wy1 + 2 && bx1 > bx0 + 6 {
        let by = y1 - 2;
        for x in bx0..=bx1 {
            let g = if x == bx0 {
                b'/'
            } else if x == bx1 {
                b'\\'
            } else {
                b'-'
            };
            ink(buf, x, by, g, 128, 20);
        }
        ink(buf, bx0 + 2, y1 - 1, b'o', 160, 12);
        ink(buf, bx1 - 2, y1 - 1, b'o', 160, 12);
        ink(buf, (bx0 + bx1) / 2, y1 - 1, b'=', 142, 26);
    }

    DiscHit {
        bounds: Rect::new(x0, y0, shell_w, shell_h),
        cx: r_lx,
        cy: r_cy,
        cx2: Some(r_rx),
        pullable: false,
    }
}

/// Phonograph platter viewed from above the front lip.
/// Deterministic per frame (preserved for unit tests and instrumental stage).
pub fn draw_record(f: &mut Frame, area: Rect, frame: usize) {
    let phase = (frame % 96) as f32 * (TAU / 96.0);
    draw_record_angle(
        f,
        area,
        VinylPose {
            angle: phase,
            ..Default::default()
        },
        frame % 96 / 2,
    );
}

fn draw_record_angle(f: &mut Frame, area: Rect, pose: VinylPose, strobe_shift: usize) -> DiscHit {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return DiscHit::default();
    }
    let width = area.width.min(140).min(area.height.saturating_mul(4));
    let height = area.height.min(width.div_ceil(3) + 2);
    let stage = centered(area, width, height);
    let w = f32::from(width);
    let h = f32::from(height);
    let wall = (w * 0.035).clamp(0.65, 2.4).min(h * 0.18);
    let rx = (w * 0.49).max(0.55);
    let ry = (rx * 0.32).min((h - wall) / 2.0).max(0.5);
    let cx = w / 2.0;
    let cy = (h - wall) / 2.0;
    let (spin_y, spin_x) = pose.angle.sin_cos();
    let light_rad = pose.light_angle.unwrap_or_else(|| 0.82 + spin_y * 0.33);
    let (light_y, light_x) = light_rad.sin_cos();
    let turns = (ry * 0.86).clamp(2.4, 11.5);
    let hover_boost = pose.hover * 24.0 + pose.energy * 14.0;
    let buf = f.buffer_mut();

    for y in 0..height {
        let v = (f32::from(y) + 0.5 - cy) / ry;
        for x in 0..width {
            let u = (f32::from(x) + 0.5 - cx) / rx;
            let r2 = u * u + v * v;
            let (glyph, front, back) = if r2 > 1.0 {
                let low = v - wall / ry;
                if v <= 0.0 || u * u + low.max(0.0).powi(2) > 1.0 {
                    continue;
                }
                let strobe = (x as usize + strobe_shift) % 3;
                if strobe == 0 {
                    (b'/', 148, 46)
                } else {
                    (b'=', 87, 24)
                }
            } else {
                let r = r2.sqrt();
                let local_x = u * spin_x + v * spin_y;
                let local_y = v * spin_x - u * spin_y;
                let tan = tangent(u, v, ry / rx);
                if (f32::from(x) + 0.5 - cx).abs() <= 0.51 && (f32::from(y) + 0.5 - cy).abs() <= 0.5
                {
                    (b'o', 255, 59)
                } else if r < 0.315 {
                    let stock = if local_y < -0.045 { 188 } else { 128 };
                    let rules = (local_y - 0.08).abs() < 0.035 || (local_y + 0.17).abs() < 0.03;
                    if rules {
                        (b'=', 48, stock)
                    } else if local_x > 0.12 {
                        (b':', 90, stock)
                    } else {
                        (b'.', 232, stock)
                    }
                } else {
                    let beam = ((u * light_x + v * light_y) / r).abs().min(1.0);
                    let light = beam.powi(8);
                    let groove = ((r + 0.016 * local_x) * turns).fract();
                    let ridge = groove < 0.32;
                    let band = (r - 0.59).abs() < 0.014 || (r - 0.81).abs() < 0.012;
                    if r > 0.962 {
                        (
                            tan,
                            (128.0 + light * 104.0 + hover_boost).min(255.0) as u8,
                            41,
                        )
                    } else if r < 0.375 || band {
                        (tan, (66.0 + light * 113.0).min(255.0) as u8, 16)
                    } else {
                        let glyph = if ridge {
                            tan
                        } else if light > 0.48 {
                            b':'
                        } else {
                            b'.'
                        };
                        let fg =
                            (if ridge { 112.0 } else { 59.0 } + light * 108.0 + hover_boost * 0.5)
                                .min(255.0);
                        (glyph, fg as u8, (20.0 + light * 59.0).min(115.0) as u8)
                    }
                }
            };
            ink(buf, stage.x + x, stage.y + y, glyph, front, back);
        }
    }

    DiscHit {
        bounds: stage,
        cx: f32::from(stage.x) + cx,
        cy: f32::from(stage.y) + cy,
        cx2: None,
        pullable: false,
    }
}

/// Interactive 3D audiophile turntable deck: machined plinth, spinnable vinyl
/// platter, and S-curved tonearm whose stylus tracks `pose.progress` across the grooves.
pub fn draw_turntable_interactive(f: &mut Frame, area: Rect, pose: VinylPose) -> DiscHit {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return DiscHit::default();
    }
    let strobe = (pose.angle.rem_euclid(TAU) * 48.0 / TAU) as usize;
    if area.width < 34 || area.height < 11 {
        return draw_record_angle(f, area, pose, strobe);
    }
    let pw = area.width.min(64);
    let ph = area.height.min(19);
    let stage = centered(area, pw, ph);
    let buf = f.buffer_mut();
    let glow = (pose.hover * 28.0) as u8;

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
                let fg = if x < left + pw / 2 {
                    142u8.saturating_add(glow)
                } else {
                    92
                };
                ink(buf, x, y, g, fg, 14);
            } else if y == bot {
                let g = if x == left {
                    b'\\'
                } else if x == right {
                    b'/'
                } else {
                    b'='
                };
                ink(buf, x, y, g, 78, 16);
            } else if y == bot - 1 {
                let g = if x == left || x == right { b'|' } else { b'_' };
                ink(buf, x, y, g, 60, 12);
            } else if x == left {
                ink(buf, x, y, b'|', 120u8.saturating_add(glow), 14);
            } else if x == right {
                ink(buf, x, y, b'|', 70, 12);
            } else {
                ink(buf, x, y, b' ', 40, 11);
            }
        }
    }

    let arm_room = (pw / 6).clamp(5, 8);
    let platter_h = ph.saturating_sub(3);
    let platter_w = pw
        .saturating_sub(arm_room + 4)
        .min(platter_h.saturating_mul(3));
    let platter = Rect::new(stage.x + 2, stage.y + 1, platter_w.max(8), platter_h);
    let hit = draw_record_angle(f, platter, pose, strobe);

    let buf = f.buffer_mut();
    let pivot_x = right.saturating_sub(3);
    let pivot_y = top + 2;
    if pivot_x > platter.x + 4 && pivot_y + 4 < bot {
        for (dx, g, v) in [(-1i16, b'(', 160u8), (0, b'O', 248), (1, b')', 160)] {
            let x = (pivot_x as i16 + dx) as u16;
            if x < right {
                ink(buf, x, pivot_y, g, v, 24);
            }
        }
        let engaged =
            pose.progress > 0.0 || pose.energy > 0.01 || pose.grabbed || pose.angle.abs() > 0.01;
        let arm_len = ph.saturating_sub(6).clamp(3, 9);
        let outer_x = platter.x + platter.width.saturating_mul(4) / 5;
        let inner_x = platter.x + platter.width.saturating_mul(3) / 5;
        let target_x = if engaged {
            let span = outer_x.saturating_sub(inner_x);
            outer_x.saturating_sub((f32::from(span) * pose.progress.clamp(0.0, 1.0)).round() as u16)
        } else {
            pivot_x.saturating_sub(1)
        };
        let micro = if engaged {
            (pose.angle * 2.0).sin() * 0.18
        } else {
            0.0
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
                (b'=', 255, if pose.grabbed { 70 } else { 44 })
            } else if engaged {
                (b'/', 210, 18)
            } else {
                (b'|', 142, 16)
            };
            ink(buf, x, y, glyph, fg, bg);
            if step == arm_len && x > left + 1 {
                ink(buf, x - 1, y, b'*', 255, 28);
            }
        }
        let strobe_on = strobe % 4 < 2;
        ink(
            buf,
            right.saturating_sub(2),
            bot.saturating_sub(2),
            if strobe_on { b'*' } else { b'.' },
            if strobe_on { 255 } else { 96 },
            14,
        );
    }

    hit
}

pub fn draw_turntable_3d(f: &mut Frame, area: Rect, frame: usize, playing: bool) {
    let spin = if playing { frame } else { 12 };
    draw_turntable_interactive(
        f,
        area,
        VinylPose {
            angle: (spin % 96) as f32 * (TAU / 96.0),
            progress: if playing { 0.35 } else { 0.0 },
            energy: if playing { 0.3 } else { 0.0 },
            ..Default::default()
        },
    );
}

/// Sculpted 3D oblique-extruded ASCII `RELOC` wordmark with a sweeping studio sheen.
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
    let sweep = ((frame % 84) as f32 / 84.0) * (f32::from(total_w) + 18.0) - 9.0;
    let solid = |x: isize, y: isize| -> bool {
        if x < 0 || y < 0 || x >= gw as isize || y >= gh as isize {
            return false;
        }
        FONT[y as usize][x as usize] == b'#'
    };
    let layers: [(u16, u16, u8, u8, u8); 3] = [
        (2, 2, b'.', 54, 9),
        (1, 1, b':', 124, 28),
        (0, 0, b'#', 246, 78),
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
                    let beam = (1.0 - ((diag - sweep).abs() / 5.5)).clamp(0.0, 1.0);
                    let top_edge = !solid(x as isize, y as isize - 1);
                    let glyph = if beam > 0.56 {
                        b'@'
                    } else if top_edge {
                        b'#'
                    } else {
                        b'='
                    };
                    let shade = (234 - y * 10) as f32 + beam * 21.0;
                    let bg = (58 - y * 6) as f32 + beam * 82.0;
                    ink(
                        buf,
                        px,
                        py,
                        glyph,
                        shade.min(255.0) as u8,
                        bg.min(176.0) as u8,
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

/// 3D depth-layered monochrome ASCII audio visualizer / horizon spectrum.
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
    let t = (frame % 4096) as f32 * 0.20;
    let ramp = b" .,:;-~=+*#%@";

    for x in 0..w {
        let nx = x as f32 / w.max(1) as f32;
        let edge_fade = (nx * PI).sin().powf(0.45);
        let (front_h, mid_h, back_h) = if active {
            if let Some(fft) = bands {
                let mirror = (nx * 2.0 - 1.0).abs();
                let pos = mirror * 31.0;
                let i0 = (pos.floor() as usize).min(31);
                let i1 = (i0 + 1).min(31);
                let frac = pos - pos.floor();
                let cur = fft[i0] * (1.0 - frac) + fft[i1] * frac;
                let left = fft[i0.saturating_sub(2)];
                let right = fft[(i0 + 2).min(31)];
                (
                    (cur * 0.94 + 0.08).clamp(0.08, 1.0),
                    (((left + right) * 0.5) * 0.78 + 0.06).clamp(0.06, 0.92),
                    (fft[(i0 + 4).min(31)] * 0.62 + 0.04).clamp(0.04, 0.78),
                )
            } else {
                let a = (nx * 13.0 - t * 1.15).sin() * 0.42
                    + (nx * 29.0 + t * 0.85).cos() * 0.33
                    + (nx * 5.0 + t * 0.5).sin() * 0.25;
                let b = (nx * 9.0 + t * 0.72).sin() * 0.5 + (nx * 21.0 - t * 0.6).cos() * 0.5;
                let c = (nx * 7.0 - t * 0.42).cos() * 0.55 + (nx * 16.0 + t * 0.35).sin() * 0.45;
                (
                    ((a.abs() * 0.92 + 0.14) * edge_fade).clamp(0.08, 1.0),
                    ((b.abs() * 0.78 + 0.12) * edge_fade).clamp(0.06, 0.9),
                    ((c.abs() * 0.62 + 0.10) * edge_fade).clamp(0.05, 0.75),
                )
            }
        } else if loading {
            let scan = ((frame % 40) as f32 / 40.0) * 2.0 - 1.0;
            let pos = scan.abs();
            let pulse = (1.0 - (nx - pos).abs() * 6.0).clamp(0.0, 1.0);
            (pulse * 0.72 + 0.08, pulse * 0.42 + 0.05, 0.08)
        } else {
            let rest = 0.10 + 0.04 * (nx * 8.0).sin().abs() * edge_fade;
            (rest, rest * 0.6, rest * 0.3)
        };
        for row in 0..h {
            let y = area.y + (h - 1 - row) as u16;
            let level = (row as f32 + 0.5) / h as f32;
            let (glyph, fg, bg) = if level <= front_h {
                let crest = (front_h - level) * h as f32;
                let idx = ((1.0 - crest.min(1.0)) * (ramp.len() - 1) as f32).round() as usize;
                let g = if crest < 0.45 {
                    b'^'
                } else {
                    ramp[idx.clamp(4, ramp.len() - 1)]
                };
                let lum = if active {
                    242 - (row * 10).min(50) as u8
                } else if loading {
                    188
                } else {
                    112
                };
                (g, lum, if active { 24 } else { 12 })
            } else if level <= mid_h {
                (b':', 118, 14)
            } else if level <= back_h {
                (b'.', 66, 9)
            } else {
                continue;
            };
            ink(buf, area.x + x as u16, y, glyph, fg, bg);
        }
    }
}

/// Delicate darkroom white stardust / fine sparkle sprinkles painted strictly
/// onto empty obsidian (`void_bg`) cells so text, art, and borders stay razor clean.
pub fn draw_sparkles(f: &mut Frame, area: Rect, frame: usize, void_bg: Color, energy: f32) {
    let area = area.intersection(f.area());
    if area.is_empty() {
        return;
    }
    let buf = f.buffer_mut();
    let t = (frame % 10_000) as f32 * 0.085;
    let boost = (energy * 48.0).min(48.0);
    for y in area.y..area.bottom() {
        let hy = u32::from(y).wrapping_mul(668_265_263);
        for x in area.x..area.right() {
            // Hash first: rejects ~97.4% of cells with 3 integer ops before touching `buf`.
            let mut h = u32::from(x).wrapping_mul(374_761_393).wrapping_add(hy);
            h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
            h ^= h >> 16;
            let bucket = h % 1000;
            if bucket >= 26 {
                continue;
            }
            let phase = (h >> 10) as f32 * 0.017;
            let speed = 0.55 + ((h >> 6) & 7) as f32 * 0.14;
            let wave = (t * speed + phase).sin() * 0.5 + 0.5;
            let twinkle = wave * wave * wave; // soft pause, brief delicate glint
            if twinkle < 0.06 {
                continue;
            }
            if buf[(x, y)].bg != void_bg || buf[(x, y)].symbol() != " " {
                continue;
            }
            // Keep inter-word gaps and label edges pristine: require blank VOID neighbors.
            let left_blank =
                x == area.x || (buf[(x - 1, y)].bg == void_bg && buf[(x - 1, y)].symbol() == " ");
            let right_blank = x + 1 >= area.right()
                || (buf[(x + 1, y)].bg == void_bg && buf[(x + 1, y)].symbol() == " ");
            if !left_blank || !right_blank {
                continue;
            }
            let (sym, lum) = if bucket < 3 && twinkle > 0.72 {
                ("✦", (152.0 + twinkle * 88.0 + boost).min(248.0) as u8)
            } else if bucket < 8 && twinkle > 0.52 {
                ("·", (102.0 + twinkle * 116.0 + boost).min(228.0) as u8)
            } else if bucket < 16 {
                (
                    "˙",
                    (52.0 + twinkle * 108.0 + boost * 0.65).min(188.0) as u8,
                )
            } else {
                (".", (38.0 + twinkle * 84.0 + boost * 0.45).min(150.0) as u8)
            };
            buf[(x, y)]
                .set_symbol(sym)
                .set_fg(grey(lum))
                .set_bg(void_bg);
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
    let rx = (f32::from(side_w) * 0.34).max(1.0);
    let ry = (f32::from(side_h) * 0.34).max(1.0);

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
    fn crops_black_letterbox_bars_on_4_3_youtube_thumbnails() {
        let img = GrayImage::from_fn(160, 120, |_, y| {
            Luma([if !(16..104).contains(&y) { 0 } else { 190 }])
        });
        let cover = decode(&encoded(img.into(), ImageFormat::Png)).unwrap();
        assert!(
            cover.aspect > 1.65,
            "expected cropped 16:9 aspect, got {}",
            cover.aspect
        );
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
    fn extended_3d_renderers_and_sparkles_stay_monochrome_and_bounded() {
        let art = picture(64, ImageFormat::Png);
        let pose = VinylPose {
            angle: 1.25,
            pull_x: 7.0,
            pull_y: -1.0,
            hover: 0.9,
            light_angle: Some(0.5),
            grabbed: true,
            progress: 0.42,
            energy: 0.65,
        };
        let void = Color::Rgb(6, 6, 6);
        let buf = render(96, 28, |f| {
            let area = f.area();
            for cell in &mut f.buffer_mut().content {
                cell.set_bg(void);
            }
            draw_logo_3d(f, Rect::new(0, 0, 64, 8), 17);
            let h1 = draw_stage_art_interactive(
                f,
                Rect::new(0, 8, 44, 14),
                area,
                Some(&art),
                ArtMode::Hd,
                pose,
                "Test Track",
            );
            assert!(!h1.bounds.is_empty());
            let h2 = draw_cassette_3d(f, Rect::new(46, 8, 48, 14), pose, "Side A Track");
            assert!(!h2.bounds.is_empty() && h2.cx2.is_some());
            draw_cover_braille(f, Rect::new(66, 0, 28, 8), &art);
            let fft = [0.6f32; 32];
            draw_spectrum_3d(f, Rect::new(0, 23, 40, 4), 23, true, false, Some(&fft));
            draw_sleeve_placeholder(f, Rect::new(42, 23, 24, 4), 23, true, true);
            draw_sparkles(f, area, 41, void, 0.5);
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
            draw_cover_hd(f, f.area(), &art);
            draw_cover_braille(f, f.area(), &art);
            draw_cover_ascii_hd(f, f.area(), &art);
            draw_cassette_3d(f, f.area(), pose, "Tiny");
            draw_turntable_3d(f, f.area(), 0, false);
            draw_spectrum_3d(f, f.area(), 0, false, true, None);
            draw_sleeve_placeholder(f, f.area(), 0, false, false);
            draw_sparkles(f, f.area(), 0, void, 0.0);
        });
    }
}
