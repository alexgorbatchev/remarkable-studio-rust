//! Fast standalone `.rm` rendering, `0..1000` numbered coordinate grid overlay, auto-cropping,
//! and live eyedropper sampling.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::imageops::FilterType;
use remarkable_ink::{CanvasProfile, Orientation};
use remarkable_render::{
    Background, CropRegion, DeviceProfile, LayerFilter, Orientation as RenderOrientation,
    RenderOptions, render_rm_to_png,
};

use crate::dsl::{GRID_WIDTH, GridBounds, GridSpace};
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

/// One named tile inside a multi-crop contact sheet (`view --sheet`).
#[derive(Clone, Debug, PartialEq)]
pub struct SheetTile {
    pub label: String,
    pub mode: ViewMode,
}

impl SheetTile {
    /// Parses a semicolon-separated sheet specification such as
    /// `full;crest:180,40,380,320;fuji:500,360,260,210`.
    pub fn parse_spec(spec: &str) -> Result<Vec<Self>> {
        let mut tiles = Vec::new();
        for raw in spec.split(';') {
            let entry = raw.trim();
            if entry.is_empty() {
                continue;
            }
            let lower = entry.to_ascii_lowercase();
            if lower == "full" {
                tiles.push(Self {
                    label: "full".to_string(),
                    mode: ViewMode::Full,
                });
            } else if lower == "auto" {
                tiles.push(Self {
                    label: "auto".to_string(),
                    mode: ViewMode::Auto,
                });
            } else if let Some((label, coords)) = entry.split_once(':') {
                let label = label.trim();
                let mode_str = if label.eq_ignore_ascii_case("crop") {
                    entry.to_string()
                } else {
                    format!("crop:{}", coords.trim())
                };
                let mode = ViewMode::parse(&mode_str)?;
                let tile_label = if label.is_empty() || label.eq_ignore_ascii_case("crop") {
                    coords.trim().to_string()
                } else {
                    label.to_string()
                };
                tiles.push(Self {
                    label: tile_label,
                    mode,
                });
            } else {
                return Err(Error::InvalidArgument(format!(
                    "invalid sheet tile '{entry}' (expected full, auto, or name:x,y,w,h)"
                )));
            }
        }
        if tiles.is_empty() {
            return Err(Error::InvalidArgument(
                "sheet spec requires at least one tile".to_string(),
            ));
        }
        Ok(tiles)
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
    /// Optional reference image path rendered side-by-side at matching canvas coordinates.
    pub compare: Option<PathBuf>,
    /// Desaturate the reference panel to neutral Rec. 709 grayscale for monochrome value studies.
    pub grayscale: bool,
    /// When `compare` is set, append a 3rd signed luminance-error heatmap panel (blue = too bright, red = too dark).
    pub diff: bool,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            mode: ViewMode::Full,
            max_dim: DEFAULT_FULL_MAX_DIM,
            grid: false,
            rev: None,
            layer: None,
            compare: None,
            grayscale: false,
            diff: false,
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
    /// Mean absolute luminance error (`0..255`) against `compare` reference when provided.
    pub luma_mae: Option<f32>,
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

        let (final_frame, luma_mae) = if let Some(ref_path) = opts.compare.as_deref() {
            let mut ref_frame = render_reference_region(
                ref_path,
                space,
                frame.region,
                frame.width,
                frame.height,
                opts.grayscale,
            )?;
            let (mut diff_frame, mae) = compute_luma_diff_frame(&ref_frame, &frame);
            if opts.grid {
                draw_grid_overlay(&mut ref_frame);
                draw_grid_overlay(&mut frame);
                if opts.diff {
                    draw_grid_overlay(&mut diff_frame);
                }
            }
            let stitched = if opts.diff {
                stitch_frames_horizontally(&[ref_frame, frame, diff_frame], 4)
            } else {
                stitch_frames_horizontally(&[ref_frame, frame], 4)
            };
            (stitched, Some(mae))
        } else {
            if opts.grid {
                draw_grid_overlay(&mut frame);
            }
            (frame, None)
        };

        let png = encode_rgba_png(final_frame.width, final_frame.height, &final_frame.rgba)?;
        Ok(ViewOutput {
            rev,
            width: final_frame.width,
            height: final_frame.height,
            region: final_frame.region,
            png,
            luma_mae,
        })
    }

    /// Renders a labelled multi-tile contact sheet (e.g. full + detail crops) in a single PNG.
    pub fn render_contact_sheet(
        &mut self,
        session: &StudioSession,
        tiles: &[SheetTile],
        tile_max_dim: u32,
        grid: bool,
        rev: Option<usize>,
        layer: Option<&str>,
    ) -> Result<ViewOutput> {
        if tiles.is_empty() {
            return Err(Error::InvalidArgument(
                "contact sheet requires at least one tile".to_string(),
            ));
        }
        let target_rev = rev.unwrap_or_else(|| session.rev());
        let space = session.space();
        let full_region = GridBounds {
            min_x: 0.0,
            min_y: 0.0,
            max_x: GRID_WIDTH,
            max_y: space.grid_height,
        };
        let dim = tile_max_dim.clamp(96, 1200);
        let mut rendered_tiles: Vec<RenderedFrame> = Vec::with_capacity(tiles.len());
        let mut cell_w = 1u32;
        let mut cell_h = 1u32;

        for tile in tiles {
            let region = match tile.mode {
                ViewMode::Full => full_region,
                ViewMode::Auto => session
                    .last_bounds()
                    .map(|b| pad_auto_bounds(b, space.grid_height))
                    .unwrap_or(full_region),
                ViewMode::Crop(b) => b.clamp(space.grid_height),
            };
            let mut frame = render_region_rgba(session, target_rev, region, dim, layer)?;
            if grid {
                draw_grid_overlay(&mut frame);
            }
            let badge = tile.label.to_ascii_uppercase();
            let bw = (badge.len() as i32) * 4 + 4;
            let lx = (frame.width as i32 - bw - 3).max(2);
            draw_label(
                &mut frame,
                lx,
                3,
                &badge,
                [18, 24, 34, 225],
                [246, 244, 238, 255],
            );
            cell_w = cell_w.max(frame.width);
            cell_h = cell_h.max(frame.height);
            rendered_tiles.push(frame);
        }

        let cols = if rendered_tiles.len() <= 1 {
            1
        } else if rendered_tiles.len() <= 4 {
            2
        } else {
            3
        };
        let rows = rendered_tiles.len().div_ceil(cols);
        let gap = 6u32;
        let out_w = (cols as u32) * cell_w + gap * (cols as u32 - 1);
        let out_h = (rows as u32) * cell_h + gap * (rows as u32 - 1);
        let mut rgba = vec![34u8; (out_w * out_h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }

        for (idx, frame) in rendered_tiles.iter().enumerate() {
            let col = (idx % cols) as u32;
            let row = (idx / cols) as u32;
            let ox = col * (cell_w + gap) + (cell_w - frame.width) / 2;
            let oy = row * (cell_h + gap) + (cell_h - frame.height) / 2;
            for y in 0..frame.height {
                let src_start = (y * frame.width * 4) as usize;
                let src_end = src_start + (frame.width * 4) as usize;
                let dst_start = (((oy + y) * out_w + ox) * 4) as usize;
                let dst_end = dst_start + (frame.width * 4) as usize;
                rgba[dst_start..dst_end].copy_from_slice(&frame.rgba[src_start..src_end]);
            }
        }

        let png = encode_rgba_png(out_w, out_h, &rgba)?;
        Ok(ViewOutput {
            rev: target_rev,
            width: out_w,
            height: out_h,
            region: full_region,
            png,
            luma_mae: None,
        })
    }

    /// Samples the composited `#rrggbb` hex color of revision `rev` at grid coordinate `(gx, gy)`.
    pub fn sample_hex(
        &mut self,
        session: &StudioSession,
        rev: usize,
        gx: f32,
        gy: f32,
    ) -> Result<String> {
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

fn render_reference_region(
    path: &Path,
    space: GridSpace,
    region: GridBounds,
    out_w: u32,
    out_h: u32,
    grayscale: bool,
) -> Result<RenderedFrame> {
    let img = image::open(path)
        .map_err(|e| Error::Png(format!("open reference {}: {e}", path.display())))?;
    let rgba_img = img.to_rgba8();
    let (src_w, src_h) = rgba_img.dimensions();
    if src_w == 0 || src_h == 0 {
        return Err(Error::Png(
            "reference image has zero dimensions".to_string(),
        ));
    }

    // Center cover-crop the reference to match the canvas aspect ratio so grid coordinates align 1:1.
    let target_aspect = f64::from(GRID_WIDTH) / f64::from(space.grid_height.max(1.0));
    let src_aspect = f64::from(src_w) / f64::from(src_h);
    let (cover_x, cover_y, cover_w, cover_h) = if src_aspect > target_aspect {
        let cw = ((f64::from(src_h) * target_aspect).round() as u32).clamp(1, src_w);
        ((src_w - cw) / 2, 0, cw, src_h)
    } else {
        let ch = ((f64::from(src_w) / target_aspect).round() as u32).clamp(1, src_h);
        (0, (src_h - ch) / 2, src_w, ch)
    };

    let u0 = (region.min_x / GRID_WIDTH).clamp(0.0, 1.0);
    let u1 = (region.max_x / GRID_WIDTH).clamp(u0, 1.0);
    let v0 = (region.min_y / space.grid_height.max(1.0)).clamp(0.0, 1.0);
    let v1 = (region.max_y / space.grid_height.max(1.0)).clamp(v0, 1.0);

    let cx = cover_x + ((u0 * cover_w as f32).floor() as u32).min(cover_w.saturating_sub(1));
    let cy = cover_y + ((v0 * cover_h as f32).floor() as u32).min(cover_h.saturating_sub(1));
    let cw = (((u1 - u0) * cover_w as f32).round() as u32)
        .max(1)
        .min(src_w.saturating_sub(cx).max(1));
    let ch = (((v1 - v0) * cover_h as f32).round() as u32)
        .max(1)
        .min(src_h.saturating_sub(cy).max(1));

    let cropped = image::imageops::crop_imm(&rgba_img, cx, cy, cw, ch).to_image();
    let resized =
        image::imageops::resize(&cropped, out_w.max(1), out_h.max(1), FilterType::Triangle);
    let mut rgba = resized.into_raw();
    if grayscale {
        for px in rgba.as_chunks_mut::<4>().0 {
            let y =
                (0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2]))
                    .round()
                    .clamp(0.0, 255.0) as u8;
            px[0] = y;
            px[1] = y;
            px[2] = y;
            px[3] = 255;
        }
    }
    Ok(RenderedFrame {
        width: out_w.max(1),
        height: out_h.max(1),
        rgba,
        region,
    })
}

fn compute_luma_diff_frame(
    ref_frame: &RenderedFrame,
    canvas: &RenderedFrame,
) -> (RenderedFrame, f32) {
    let w = canvas.width;
    let h = canvas.height;
    let mut out = vec![0u8; (w * h * 4) as usize];
    let mut sum_abs = 0.0_f64;
    let n = (w as usize) * (h as usize);

    for i in 0..n {
        let o = i * 4;
        let rl = 0.2126 * f32::from(ref_frame.rgba[o])
            + 0.7152 * f32::from(ref_frame.rgba[o + 1])
            + 0.0722 * f32::from(ref_frame.rgba[o + 2]);
        let cl = 0.2126 * f32::from(canvas.rgba[o])
            + 0.7152 * f32::from(canvas.rgba[o + 1])
            + 0.0722 * f32::from(canvas.rgba[o + 2]);
        let err = cl - rl; // > 0: canvas too bright (darken); < 0: canvas too dark (lighten)
        sum_abs += f64::from(err.abs());

        let (r, g, b) = if err.abs() < 12.0 {
            (28u8, 30u8, 34u8)
        } else if err > 0.0 {
            // Canvas too bright -> cool cyan-blue intensity
            let t = ((err - 12.0) / 140.0).clamp(0.0, 1.0);
            (
                (28.0 + t * 24.0) as u8,
                (55.0 + t * 145.0) as u8,
                (110.0 + t * 145.0) as u8,
            )
        } else {
            // Canvas too dark -> warm coral-red intensity
            let t = ((-err - 12.0) / 140.0).clamp(0.0, 1.0);
            (
                (120.0 + t * 135.0) as u8,
                (42.0 + t * 68.0) as u8,
                (34.0 + t * 22.0) as u8,
            )
        };
        out[o] = r;
        out[o + 1] = g;
        out[o + 2] = b;
        out[o + 3] = 255;
    }

    let mae = if n > 0 {
        (sum_abs / n as f64) as f32
    } else {
        0.0
    };
    (
        RenderedFrame {
            width: w,
            height: h,
            rgba: out,
            region: canvas.region,
        },
        mae,
    )
}

fn stitch_frames_horizontally(frames: &[RenderedFrame], gap: u32) -> RenderedFrame {
    let h = frames.first().map(|f| f.height).unwrap_or(1);
    let total_w: u32 =
        frames.iter().map(|f| f.width).sum::<u32>() + gap * frames.len().saturating_sub(1) as u32;
    let mut rgba = vec![44u8; (total_w * h * 4) as usize];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let mut x_off = 0u32;
    for f in frames {
        for y in 0..h.min(f.height) {
            let src_start = (y * f.width * 4) as usize;
            let src_end = src_start + (f.width * 4) as usize;
            let dst_start = ((y * total_w + x_off) * 4) as usize;
            let dst_end = dst_start + (f.width * 4) as usize;
            rgba[dst_start..dst_end].copy_from_slice(&f.rgba[src_start..src_end]);
        }
        x_off += f.width + gap;
    }
    RenderedFrame {
        width: total_w,
        height: h,
        rgba,
        region: frames.first().map(|f| f.region).unwrap_or(GridBounds {
            min_x: 0.0,
            min_y: 0.0,
            max_x: GRID_WIDTH,
            max_y: GRID_WIDTH,
        }),
    }
}

fn decode_png_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder
        .read_info()
        .map_err(|e| Error::Png(format!("decode header: {e}")))?;
    let output_size = reader
        .output_buffer_size()
        .ok_or_else(|| Error::Png("decoded image exceeds addressable buffer size".to_owned()))?;
    let mut buf = vec![0u8; output_size];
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
    match ch.to_ascii_uppercase() {
        '0' | 'O' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' | 'I' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' | 'S' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'C' => [0b111, 0b100, 0b100, 0b100, 0b111],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b111, 0b100, 0b101, 0b101, 0b111],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'J' => [0b001, 0b001, 0b001, 0b101, 0b111],
        'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b111, 0b101, 0b101, 0b101, 0b101],
        'P' => [0b111, 0b101, 0b111, 0b100, 0b100],
        'Q' => [0b111, 0b101, 0b101, 0b111, 0b001],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        'W' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        '_' => [0b000, 0b000, 0b000, 0b000, 0b111],
        ':' => [0b000, 0b010, 0b000, 0b010, 0b000],
        ',' => [0b000, 0b000, 0b000, 0b010, 0b100],
        _ => [0; 5],
    }
}
