//! Fast standalone `.rm` rendering, `0..1000` numbered coordinate grid overlay, auto-cropping,
//! and live eyedropper sampling.

use std::collections::HashMap;
use std::io::Cursor;

use remarkable_ink::{CanvasProfile, Orientation};
use remarkable_render::{
    Background, CropRegion, DeviceProfile, LayerFilter, Orientation as RenderOrientation,
    RenderOptions, render_rm_to_png,
};

use crate::dsl::{GRID_WIDTH, GridBounds};
use crate::error::{Error, Result};
use crate::session::StudioSession;

/// Default longest-edge resolution for token-efficient full-page vision feedback.
pub const DEFAULT_FULL_MAX_DIM: u32 = 512;
/// Default longest-edge resolution for zoomed region crops.
pub const DEFAULT_CROP_MAX_DIM: u32 = 384;

/// How to frame a visual preview of the canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ViewMode {
    /// Entire page scaled to `max_dim`.
    Full,
    /// Automatically zooms around the latest batch's dirty bounding box (falls back to `Full`).
    Auto,
    /// Explicit crop rectangle in `0..1000` grid coordinates.
    Crop(GridBounds),
}

impl ViewMode {
    /// Parses `full`, `auto`, or `crop:x,y,w,h` (grid coordinates).
    pub fn parse(spec: &str) -> Result<Self> {
        let lower = spec.trim().to_ascii_lowercase();
        match lower.as_str() {
            "full" => Ok(Self::Full),
            "auto" => Ok(Self::Auto),
            _ => {
                let coords = lower.strip_prefix("crop:").ok_or_else(|| {
                    Error::InvalidArgument(format!(
                        "invalid view mode '{spec}' (expected full, auto, or crop:x,y,w,h)"
                    ))
                })?;
                let parts: Vec<f32> = coords
                    .split(',')
                    .map(|p| {
                        p.trim().parse::<f32>().map_err(|_| {
                            Error::InvalidArgument(format!("invalid crop coordinate '{p}'"))
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                if parts.len() != 4 || parts[2] <= 0.0 || parts[3] <= 0.0 {
                    return Err(Error::InvalidArgument(
                        "crop expects x,y,w,h with positive w and h".to_string(),
                    ));
                }
                Ok(Self::Crop(GridBounds {
                    min_x: parts[0],
                    min_y: parts[1],
                    max_x: parts[0] + parts[2],
                    max_y: parts[1] + parts[3],
                }))
            }
        }
    }
}

/// Options controlling rendered studio previews.
#[derive(Clone, Debug)]
pub struct ViewOptions {
    pub mode: ViewMode,
    pub max_dim: u32,
    pub grid: bool,
    pub rev: Option<usize>,
    pub layer: Option<String>,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            mode: ViewMode::Full,
            max_dim: DEFAULT_FULL_MAX_DIM,
            grid: false,
            rev: None,
            layer: None,
        }
    }
}

/// Decoded RGBA image along with the grid rectangle it covers.
#[derive(Clone, Debug)]
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub region: GridBounds,
}

/// Decoded RGBA + encoded PNG preview returned by [`StudioRenderer`].
#[derive(Clone, Debug)]
pub struct ViewOutput {
    pub rev: usize,
    pub width: u32,
    pub height: u32,
    pub region: GridBounds,
    pub png: Vec<u8>,
}

/// In-memory revision-keyed renderer with eyedropper support.
#[derive(Default)]
pub struct StudioRenderer {
    /// Cached full-canvas RGBA frame for eyedropper sampling and fast re-use, keyed by `(rev, max_dim)`.
    cache: HashMap<(usize, u32, String), RenderedFrame>,
}

impl StudioRenderer {
    /// Creates an empty renderer cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops cached frames above `max_rev` (e.g. after undo + new paint branch).
    pub fn invalidate_above(&mut self, max_rev: usize) {
        self.cache.retain(|(rev, _, _), _| *rev <= max_rev);
    }

    /// Renders a PNG preview of `session` according to `opts`.
    pub fn render_view(
        &mut self,
        session: &StudioSession,
        opts: &ViewOptions,
    ) -> Result<ViewOutput> {
        let rev = opts.rev.unwrap_or_else(|| session.rev());
        let space = session.space();
        let full_region = GridBounds {
            min_x: 0.0,
            min_y: 0.0,
            max_x: GRID_WIDTH,
            max_y: space.grid_height,
        };

        let region = match opts.mode {
            ViewMode::Full => full_region,
            ViewMode::Auto => session
                .last_bounds()
                .map(|b| pad_auto_bounds(b, space.grid_height))
                .unwrap_or(full_region),
            ViewMode::Crop(b) => b.clamp(space.grid_height),
        };
        let is_full =
            region.width() >= GRID_WIDTH - 1.0 && region.height() >= space.grid_height - 1.0;

        let max_dim = opts.max_dim.clamp(64, 2400);
        let layer_key = opts.layer.clone().unwrap_or_default();

        let mut frame = if is_full {
            if let Some(cached) = self.cache.get(&(rev, max_dim, layer_key.clone())) {
                cached.clone()
            } else {
                let rendered =
                    render_region_rgba(session, rev, region, max_dim, opts.layer.as_deref())?;
                if self.cache.len() > 64 {
                    self.cache.clear();
                }
                self.cache
                    .insert((rev, max_dim, layer_key), rendered.clone());
                rendered
            }
        } else {
            render_region_rgba(session, rev, region, max_dim, opts.layer.as_deref())?
        };

        if opts.grid {
            draw_grid_overlay(&mut frame);
        }

        let png = encode_rgba_png(frame.width, frame.height, &frame.rgba)?;
        Ok(ViewOutput {
            rev,
            width: frame.width,
            height: frame.height,
            region: frame.region,
            png,
        })
    }

    /// Samples the live composited `#rrggbb` hex color at grid coordinate `(gx, gy)`.
    pub fn sample_hex(&mut self, session: &StudioSession, gx: f32, gy: f32) -> Result<String> {
        let rev = session.rev();
        let space = session.space();
        let sample_dim = 512u32;
        let key = (rev, sample_dim, String::new());
        if !self.cache.contains_key(&key) {
            let full = GridBounds {
                min_x: 0.0,
                min_y: 0.0,
                max_x: GRID_WIDTH,
                max_y: space.grid_height,
            };
            let rendered = render_region_rgba(session, rev, full, sample_dim, None)?;
            self.cache.insert(key.clone(), rendered);
        }
        let frame = &self.cache[&key];
        let u = (gx / GRID_WIDTH).clamp(0.0, 1.0);
        let v = (gy / space.grid_height).clamp(0.0, 1.0);
        let px = ((u * (frame.width.saturating_sub(1)) as f32).round() as u32)
            .min(frame.width.saturating_sub(1));
        let py = ((v * (frame.height.saturating_sub(1)) as f32).round() as u32)
            .min(frame.height.saturating_sub(1));
        let idx = ((py * frame.width + px) * 4) as usize;
        Ok(format!(
            "#{:02x}{:02x}{:02x}",
            frame.rgba[idx],
            frame.rgba[idx + 1],
            frame.rgba[idx + 2]
        ))
    }
}

fn pad_auto_bounds(b: GridBounds, grid_height: f32) -> GridBounds {
    let min_span = 180.0_f32;
    let w = b.width().max(min_span);
    let h = b.height().max(min_span);
    let cx = 0.5 * (b.min_x + b.max_x);
    let cy = 0.5 * (b.min_y + b.max_y);
    let half_w = w * 0.65;
    let half_h = h * 0.65;
    GridBounds {
        min_x: (cx - half_w).max(0.0),
        min_y: (cy - half_h).max(0.0),
        max_x: (cx + half_w).min(GRID_WIDTH),
        max_y: (cy + half_h).min(grid_height),
    }
}

fn map_profile(p: CanvasProfile) -> DeviceProfile {
    match p {
        CanvasProfile::Remarkable2 => DeviceProfile::Remarkable2,
        CanvasProfile::PaperPro => DeviceProfile::PaperPro,
        CanvasProfile::PaperProMove => DeviceProfile::PaperProMove,
    }
}

fn map_orientation(o: Orientation) -> RenderOrientation {
    match o {
        Orientation::Portrait => RenderOrientation::Portrait,
        Orientation::Landscape => RenderOrientation::Landscape,
    }
}

fn render_region_rgba(
    session: &StudioSession,
    rev: usize,
    region: GridBounds,
    max_dim: u32,
    layer: Option<&str>,
) -> Result<RenderedFrame> {
    let rm_bytes = session.to_rm_bytes_at(rev)?;
    let space = session.space();
    let reg_w = region.width().max(1.0);
    let reg_h = region.height().max(1.0);
    let (out_w, out_h) = if reg_w >= reg_h {
        let h = ((max_dim as f32) * (reg_h / reg_w)).round().max(1.0) as u32;
        (max_dim, h)
    } else {
        let w = ((max_dim as f32) * (reg_w / reg_h)).round().max(1.0) as u32;
        (w, max_dim)
    };

    let mut opts = RenderOptions::for_device(
        map_profile(space.profile),
        map_orientation(space.orientation),
    )
    .with_background(Background::Paper)
    .with_output_size(out_w, out_h);

    if let Some(name) = layer {
        opts = opts.with_layer_filter(LayerFilter::Names(vec![name.to_string()]));
    }

    let is_crop = reg_w < GRID_WIDTH - 1.0 || reg_h < space.grid_height - 1.0;
    if is_crop {
        let top_left = space.to_native(region.min_x, region.min_y);
        let native_w = reg_w * space.native_per_grid;
        let native_h = reg_h * space.native_per_grid;
        opts = opts.with_crop(CropRegion::Coordinates {
            x: f64::from(top_left.x),
            y: f64::from(top_left.y),
            width: f64::from(native_w.max(1.0)),
            height: f64::from(native_h.max(1.0)),
        });
    }

    let png_bytes = render_rm_to_png(&rm_bytes, &opts)?;
    let (width, height, rgba) = decode_png_rgba(&png_bytes)?;
    Ok(RenderedFrame {
        width,
        height,
        rgba,
        region,
    })
}

fn decode_png_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder
        .read_info()
        .map_err(|e| Error::Png(format!("decode header: {e}")))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| Error::Png(format!("decode frame: {e}")))?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &[r, g, b] in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        other => {
            return Err(Error::Png(format!("unexpected color type {other:?}")));
        }
    };
    Ok((info.width, info.height, rgba))
}

fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| Error::Png(format!("write header: {e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| Error::Png(format!("write data: {e}")))?;
    }
    Ok(out)
}

/// Draws a clean `0..1000` numbered coordinate grid directly onto `frame` so agents can read
/// exact DSL coordinates straight from the PNG preview.
fn draw_grid_overlay(frame: &mut RenderedFrame) {
    let w = frame.width as i32;
    let h = frame.height as i32;
    if w < 32 || h < 32 {
        return;
    }
    let reg = frame.region;
    let span = reg.width().max(reg.height());
    let step: f32 = if span <= 220.0 {
        25.0
    } else if span <= 520.0 {
        50.0
    } else {
        100.0
    };

    let line_col = [26u8, 86, 152, 92];
    let major_col = [26u8, 86, 152, 138];
    let bg_pill = [250u8, 248, 242, 210];
    let text_col = [18u8, 52, 96, 255];

    // Vertical grid lines & top X labels
    let first_x = (reg.min_x / step).ceil() * step;
    let mut gx = first_x;
    while gx <= reg.max_x + 0.01 {
        let u = (gx - reg.min_x) / reg.width().max(1.0);
        let px = (u * (w - 1) as f32).round() as i32;
        if px >= 0 && px < w {
            let major = (gx.round() as i32) % 200 == 0;
            let col = if major { major_col } else { line_col };
            for py in 0..h {
                blend_pixel(&mut frame.rgba, w, h, px, py, col);
            }
            let label = format!("{}", gx.round() as i32);
            let lx = (px + 3).min(w - (label.len() as i32 * 4 + 3));
            draw_label(frame, lx.max(2), 3, &label, bg_pill, text_col);
        }
        gx += step;
    }

    // Horizontal grid lines & left Y labels
    let first_y = (reg.min_y / step).ceil() * step;
    let mut gy = first_y;
    while gy <= reg.max_y + 0.01 {
        let v = (gy - reg.min_y) / reg.height().max(1.0);
        let py = (v * (h - 1) as f32).round() as i32;
        if py >= 0 && py < h {
            let major = (gy.round() as i32) % 200 == 0;
            let col = if major { major_col } else { line_col };
            for px in 0..w {
                blend_pixel(&mut frame.rgba, w, h, px, py, col);
            }
            if py >= 12 {
                let label = format!("{}", gy.round() as i32);
                let ly = (py + 2).min(h - 9);
                draw_label(frame, 3, ly, &label, bg_pill, text_col);
            }
        }
        gy += step;
    }
}

fn blend_pixel(rgba: &mut [u8], w: i32, h: i32, x: i32, y: i32, src: [u8; 4]) {
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let idx = ((y * w + x) * 4) as usize;
    let a = f32::from(src[3]) / 255.0;
    let inv = 1.0 - a;
    for c in 0..3 {
        let dst = f32::from(rgba[idx + c]);
        rgba[idx + c] = (dst * inv + f32::from(src[c]) * a)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
    rgba[idx + 3] = 255;
}

fn draw_label(frame: &mut RenderedFrame, x: i32, y: i32, text: &str, bg: [u8; 4], fg: [u8; 4]) {
    let w = frame.width as i32;
    let h = frame.height as i32;
    let bw = (text.len() as i32) * 4 + 2;
    let bh = 7;
    for dy in 0..bh {
        for dx in 0..bw {
            blend_pixel(&mut frame.rgba, w, h, x + dx - 1, y + dy - 1, bg);
        }
    }
    for (i, ch) in text.chars().enumerate() {
        let bits = digit_3x5(ch);
        let ox = x + (i as i32) * 4;
        for (row, &mask) in bits.iter().enumerate() {
            for col in 0..3 {
                if (mask >> (2 - col)) & 1 == 1 {
                    blend_pixel(&mut frame.rgba, w, h, ox + col, y + row as i32, fg);
                }
            }
        }
    }
}

fn digit_3x5(ch: char) -> [u8; 5] {
    match ch {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        _ => [0; 5],
    }
}
