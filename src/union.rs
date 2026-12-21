//! Pure-Rust 2D boolean shape union, directional scanline filling, and integer-keyed
//! marching-squares boundary contour extraction for seamless compound silhouettes.

use std::collections::BTreeMap;

use remarkable_ink::{Vec2, simplify_polyline_rdp};

/// One additive or subtractive polygon inside a compound `union` block.
#[derive(Clone, Debug)]
pub(crate) struct UnionShape {
    pub additive: bool,
    pub verts: Vec<(f32, f32)>,
}

/// One directional fill sweep segment `(start, end, gradient_t)`.
pub(crate) type FillSweep = ((f32, f32), (f32, f32), f32);

/// Extracted unified fill segments and smooth closed outer/cavity outline contours.
#[derive(Clone, Debug)]
pub(crate) struct UnionResult {
    /// Directional fill sweeps `(p0, p1, t_gradient)` ordered across the union along `angle_deg`.
    pub fill_sweeps: Vec<FillSweep>,
    /// Closed smooth boundary loops (both outer silhouettes and interior hole outlines).
    pub contours: Vec<Vec<(f32, f32)>>,
}

/// Evaluates the boolean union of `shapes` and extracts directional fill sweeps and smooth
/// outer/cavity boundary contours with zero internal seams.
pub(crate) fn compute_union(
    shapes: &[UnionShape],
    angle_deg: f32,
    fill_step: f32,
    requested_res: f32,
) -> Option<UnionResult> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for s in shapes.iter().filter(|s| s.additive) {
        for &(x, y) in &s.verts {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if !min_x.is_finite() || max_x <= min_x || max_y <= min_y {
        return None;
    }

    let span_x = max_x - min_x;
    let span_y = max_y - min_y;
    let max_dim_cells = 480.0_f32;
    let res = requested_res
        .clamp(0.6, 8.0)
        .max(span_x.max(span_y) / max_dim_cells);

    let pad = res * 2.5;
    let ox = min_x - pad;
    let oy = min_y - pad;
    let gw = (((span_x + 2.0 * pad) / res).ceil() as usize).clamp(8, 512);
    let gh = (((span_y + 2.0 * pad) / res).ceil() as usize).clamp(8, 512);

    let mut mask = vec![false; gw * gh];
    let mut xs = Vec::new();
    for shape in shapes {
        if shape.verts.len() < 3 {
            continue;
        }
        let mut s_min_y = f32::INFINITY;
        let mut s_max_y = f32::NEG_INFINITY;
        for &(_, y) in &shape.verts {
            s_min_y = s_min_y.min(y);
            s_max_y = s_max_y.max(y);
        }
        let ry0 = (((s_min_y - oy) / res).floor() as isize).clamp(0, gh as isize - 1) as usize;
        let ry1 = (((s_max_y - oy) / res).ceil() as isize).clamp(0, gh as isize - 1) as usize;

        for ry in ry0..=ry1 {
            let py = oy + (ry as f32 + 0.5) * res;
            xs.clear();
            let n = shape.verts.len();
            for i in 0..n {
                let (x0, y0) = shape.verts[i];
                let (x1, y1) = shape.verts[(i + 1) % n];
                if (y0 <= py && y1 > py) || (y1 <= py && y0 > py) {
                    let frac = (py - y0) / (y1 - y0);
                    xs.push(x0 + frac * (x1 - x0));
                }
            }
            xs.sort_by(f32::total_cmp);
            for &[xa, xb] in xs.as_chunks::<2>().0 {
                let rx0 = (((xa - ox) / res - 0.5).ceil() as isize).clamp(0, gw as isize) as usize;
                let rx1 = (((xb - ox) / res - 0.5).floor() as isize).clamp(-1, gw as isize - 1);
                if rx1 >= rx0 as isize {
                    let row = ry * gw;
                    for rx in rx0..=(rx1 as usize) {
                        mask[row + rx] = shape.additive;
                    }
                }
            }
        }
    }

    // 1. Directional scanline fills across the merged occupancy mask.
    let fill_sweeps = extract_fill_sweeps(&mask, gw, gh, ox, oy, res, angle_deg, fill_step);

    // 2. Integer half-grid marching-squares contour extraction (outer + interior hole boundaries).
    let contours = extract_contours(&mask, gw, gh, ox, oy, res);

    Some(UnionResult {
        fill_sweeps,
        contours,
    })
}

#[allow(clippy::too_many_arguments)]
fn extract_fill_sweeps(
    mask: &[bool],
    gw: usize,
    gh: usize,
    ox: f32,
    oy: f32,
    res: f32,
    angle_deg: f32,
    fill_step: f32,
) -> Vec<FillSweep> {
    let corners = [
        (ox, oy),
        (ox + gw as f32 * res, oy),
        (ox + gw as f32 * res, oy + gh as f32 * res),
        (ox, oy + gh as f32 * res),
    ];
    let rad = angle_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let rot = |(x, y): (f32, f32)| (x * cos_a + y * sin_a, -x * sin_a + y * cos_a);
    let inv = |(rx, ry): (f32, f32)| (rx * cos_a - ry * sin_a, rx * sin_a + ry * cos_a);

    let mut min_rx = f32::INFINITY;
    let mut max_rx = f32::NEG_INFINITY;
    let mut min_ry = f32::INFINITY;
    let mut max_ry = f32::NEG_INFINITY;
    for c in corners {
        let (rx, ry) = rot(c);
        min_rx = min_rx.min(rx);
        max_rx = max_rx.max(rx);
        min_ry = min_ry.min(ry);
        max_ry = max_ry.max(ry);
    }

    let step_y = fill_step.max(1.5);
    let step_x = (res * 0.75).max(0.75);
    let rows = (((max_ry - min_ry) / step_y).ceil() as usize + 1).clamp(2, 220);
    let cols = (((max_rx - min_rx) / step_x).ceil() as usize + 1).clamp(2, 900);

    let sample = |x: f32, y: f32| -> bool {
        let gx = ((x - ox) / res).floor() as isize;
        let gy = ((y - oy) / res).floor() as isize;
        if gx < 0 || gy < 0 || gx >= gw as isize || gy >= gh as isize {
            false
        } else {
            mask[gy as usize * gw + gx as usize]
        }
    };

    // Track actual populated row range so the gradient spans [0..1] across the real silhouette.
    type RawRun = (usize, (f32, f32), (f32, f32));
    let mut raw_runs: Vec<RawRun> = Vec::new();
    let mut first_row = usize::MAX;
    let mut last_row = 0usize;

    for row in 0..rows {
        let ry = min_ry + (max_ry - min_ry) * (row as f32 / (rows - 1) as f32);
        let mut run_start: Option<(f32, f32)> = None;
        let mut last_inside = (0.0_f32, 0.0_f32);
        for col in 0..cols {
            let rx = min_rx + (max_rx - min_rx) * (col as f32 / (cols - 1) as f32);
            let pt = inv((rx, ry));
            if sample(pt.0, pt.1) {
                if run_start.is_none() {
                    run_start = Some(pt);
                }
                last_inside = pt;
            } else if let Some(start) = run_start.take()
                && (last_inside.0 - start.0).hypot(last_inside.1 - start.1) >= 0.9
            {
                first_row = first_row.min(row);
                last_row = last_row.max(row);
                raw_runs.push((row, start, last_inside));
            }
        }
        if let Some(start) = run_start
            && (last_inside.0 - start.0).hypot(last_inside.1 - start.1) >= 0.9
        {
            first_row = first_row.min(row);
            last_row = last_row.max(row);
            raw_runs.push((row, start, last_inside));
        }
    }

    let row_span = last_row.saturating_sub(first_row).max(1) as f32;
    raw_runs
        .into_iter()
        .map(|(row, a, b)| {
            let t = ((row.saturating_sub(first_row)) as f32 / row_span).clamp(0.0, 1.0);
            (a, b, t)
        })
        .collect()
}

fn extract_contours(
    mask: &[bool],
    gw: usize,
    gh: usize,
    ox: f32,
    oy: f32,
    res: f32,
) -> Vec<Vec<(f32, f32)>> {
    let at = |x: usize, y: usize| -> u8 { u8::from(mask[y * gw + x]) };
    let mut adj: BTreeMap<(i32, i32), Vec<(i32, i32)>> = BTreeMap::new();

    for y in 0..gh.saturating_sub(1) {
        for x in 0..gw.saturating_sub(1) {
            let tl = at(x, y);
            let tr = at(x + 1, y);
            let br = at(x + 1, y + 1);
            let bl = at(x, y + 1);
            let case = (tl << 3) | (tr << 2) | (br << 1) | bl;
            if case == 0 || case == 15 {
                continue;
            }
            let xi = x as i32;
            let yi = y as i32;
            let top = (2 * xi + 1, 2 * yi);
            let right = (2 * xi + 2, 2 * yi + 1);
            let bottom = (2 * xi + 1, 2 * yi + 2);
            let left = (2 * xi, 2 * yi + 1);

            let mut add = |u: (i32, i32), v: (i32, i32)| {
                adj.entry(u).or_default().push(v);
            };
            match case {
                1 => add(left, bottom),
                2 => add(bottom, right),
                3 => add(left, right),
                4 => add(right, top),
                5 => {
                    add(left, top);
                    add(bottom, right);
                }
                6 => add(bottom, top),
                7 => add(left, top),
                8 => add(top, left),
                9 => add(top, bottom),
                10 => {
                    add(top, right);
                    add(bottom, left);
                }
                11 => add(top, right),
                12 => add(right, left),
                13 => add(right, bottom),
                14 => add(bottom, left),
                _ => {}
            }
        }
    }

    // Chain directed half-grid segments into closed contour loops.
    let mut loops: Vec<Vec<(f32, f32)>> = Vec::new();
    let keys: Vec<(i32, i32)> = adj.keys().copied().collect();
    for start in keys {
        loop {
            let next_opt = adj.get_mut(&start).and_then(Vec::pop);
            let Some(mut curr) = next_opt else {
                break;
            };
            let mut chain = vec![start, curr];
            while curr != start {
                let Some(next) = adj.get_mut(&curr).and_then(Vec::pop) else {
                    break;
                };
                chain.push(next);
                curr = next;
                if chain.len() > 20_000 {
                    break;
                }
            }
            if chain.len() < 5 {
                continue;
            }
            // Drop duplicate closing point while smoothing cyclically.
            if chain.first() == chain.last() {
                chain.pop();
            }
            let mut pts: Vec<(f32, f32)> = chain
                .into_iter()
                .map(|(hx, hy)| {
                    (
                        ox + (hx as f32 * 0.5 + 0.5) * res,
                        oy + (hy as f32 * 0.5 + 0.5) * res,
                    )
                })
                .collect();

            // Two cyclic Laplacian smoothing passes remove marching-squares staircase kinks.
            for _ in 0..2 {
                let n = pts.len();
                let mut smoothed = Vec::with_capacity(n);
                for i in 0..n {
                    let prev = pts[(i + n - 1) % n];
                    let curr = pts[i];
                    let next = pts[(i + 1) % n];
                    smoothed.push((
                        0.25 * prev.0 + 0.5 * curr.0 + 0.25 * next.0,
                        0.25 * prev.1 + 0.5 * curr.1 + 0.25 * next.1,
                    ));
                }
                pts = smoothed;
            }

            // Light geometric simplification keeps curves silky and compact.
            let vec2s: Vec<Vec2> = pts.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
            let simplified = simplify_polyline_rdp(&vec2s, (res * 0.35).max(0.35)).unwrap_or(vec2s);
            if simplified.len() < 4 {
                continue;
            }
            let mut closed: Vec<(f32, f32)> = simplified.into_iter().map(|v| (v.x, v.y)).collect();
            closed.push(closed[0]);
            loops.push(closed);
        }
    }
    loops
}
