/// Floats per vertex emitted by [`StrokeTessellator`]: `[x, y, ox, oy, side]`.
pub(crate) const STROKE_FLOATS_PER_VERTEX: usize = 5;

/// Reusable scratch buffers for smoothing and tessellating strokes without
/// per-frame heap allocations.
#[derive(Default)]
pub(crate) struct StrokeTessellator {
    smooth_a: Vec<(f64, f64)>,
    smooth_b: Vec<(f64, f64)>,
}

impl StrokeTessellator {
    /// Smooth `points` with three rounds of Chaikin corner cutting and emit a
    /// view-invariant triangle-strip ribbon into `out`.
    ///
    /// Each polyline point emits two vertices `[x, y, ox, oy, side]` in source
    /// space (`side = +/-1`). The vertex shader applies zoom/pan to `(x, y)`
    /// and scales `(ox, oy)` by `half_width` in buffer pixels, so cached strips
    /// stay valid across pan, zoom, and scale changes.
    pub(crate) fn tessellate_into(&mut self, points: &[(f64, f64)], out: &mut Vec<f32>) {
        out.clear();
        if points.len() < 2 {
            return;
        }
        let smoothed = smooth_stroke_into(points, &mut self.smooth_a, &mut self.smooth_b);
        build_stroke_strip_into(smoothed, out);
    }
}

fn chaikin_pass(src: &[(f64, f64)], dst: &mut Vec<(f64, f64)>) {
    dst.clear();
    dst.reserve(src.len().saturating_mul(2));
    dst.push(src[0]);
    for pair in src.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        dst.push((x0 * 0.75 + x1 * 0.25, y0 * 0.75 + y1 * 0.25));
        dst.push((x0 * 0.25 + x1 * 0.75, y0 * 0.25 + y1 * 0.75));
    }
    dst.push(*src.last().expect("len >= 3"));
}

/// Smooth a polyline with three rounds of Chaikin corner cutting. The
/// endpoints are kept in place.
fn smooth_stroke_into<'a>(
    points: &'a [(f64, f64)],
    buf_a: &'a mut Vec<(f64, f64)>,
    buf_b: &'a mut Vec<(f64, f64)>,
) -> &'a [(f64, f64)] {
    if points.len() < 3 {
        return points;
    }

    // Chaikin corner cutting: each iteration cuts every corner by 25%/75%,
    // halving the wiggle amplitude and doubling the point count (n -> 2n -> 4n
    // -> 8n). Three iterations approximates a quadratic B-spline and shaves
    // residual mouse noise down to ~1/8 of its input amplitude -- small enough
    // to disappear under the fragment AA band.
    //
    // Pre-size `buf_b` once for the final 8x output so pass 3 never reallocates;
    // `buf_a` only needs 4x capacity for the middle pass.
    buf_b.clear();
    buf_b.reserve(points.len().saturating_mul(8));
    chaikin_pass(points, buf_b);
    chaikin_pass(buf_b, buf_a);
    chaikin_pass(buf_a, buf_b);
    buf_b.as_slice()
}

/// Tessellate a source-space polyline into a triangle-strip ribbon of unit
/// perpendicular offsets. Interior vertices use a miter join, clamped to
/// `MITER_LIMIT` to avoid spikes on sharp turns.
fn build_stroke_strip_into(points: &[(f64, f64)], out: &mut Vec<f32>) {
    if points.len() < 2 {
        return;
    }
    const MITER_LIMIT: f64 = 4.0;
    const MITER_LIMIT_SQ: f64 = MITER_LIMIT * MITER_LIMIT;

    let n = points.len();
    out.reserve(n * 2 * STROKE_FLOATS_PER_VERTEX);

    // Left-hand perpendicular of the unit edge direction from p0 to p1.
    let edge_normal = |(x0, y0): (f64, f64), (x1, y1): (f64, f64)| -> (f64, f64) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = (dx * dx + dy * dy).sqrt().max(1e-9);
        (-dy / len, dx / len)
    };

    // Each interior vertex only needs its incoming and outgoing edge normals,
    // so carry the previous one forward instead of precomputing them all.
    let mut prev_normal = edge_normal(points[0], points[1]);

    for i in 0..n {
        let (px, py) = points[i];
        let (ox, oy) = if i == 0 || i + 1 == n {
            prev_normal
        } else {
            let (inx, iny) = prev_normal;
            let (onx, ony) = edge_normal(points[i], points[i + 1]);
            prev_normal = (onx, ony);
            let bx = inx + onx;
            let by = iny + ony;
            let blen_sq = bx * bx + by * by;
            if blen_sq < 1e-6 {
                // Anti-parallel edges (a near-180deg fold): fall back to the
                // incoming normal so the strip stays continuous.
                (inx, iny)
            } else {
                // With unit normals, `denom = b · in = |b| * cos(theta/2)`.
                // The unclamped miter offset is `(b / |b|) / cos(theta/2) = b / denom`,
                // avoiding a sqrt on almost all vertices.
                let denom = bx * inx + by * iny;
                if denom > 0.0 && blen_sq <= MITER_LIMIT_SQ * denom * denom {
                    let inv = 1.0 / denom;
                    (bx * inv, by * inv)
                } else {
                    let scale = MITER_LIMIT / blen_sq.sqrt();
                    (bx * scale, by * scale)
                }
            }
        };

        let px = px as f32;
        let py = py as f32;
        let ox = ox as f32;
        let oy = oy as f32;
        out.extend_from_slice(&[px, py, ox, oy, 1.0, px, py, -ox, -oy, -1.0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_smooth(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
        if points.len() < 3 {
            return points.to_vec();
        }
        let mut a = points.to_vec();
        let mut b = Vec::new();
        for _ in 0..3 {
            b.clear();
            b.push(a[0]);
            for pair in a.windows(2) {
                let (x0, y0) = pair[0];
                let (x1, y1) = pair[1];
                b.push((x0 * 0.75 + x1 * 0.25, y0 * 0.75 + y1 * 0.25));
                b.push((x0 * 0.25 + x1 * 0.75, y0 * 0.25 + y1 * 0.75));
            }
            b.push(*a.last().unwrap());
            std::mem::swap(&mut a, &mut b);
        }
        a
    }

    fn reference_buffer_strip(
        points: &[(f64, f64)],
        half_width: f64,
        pan: (f64, f64),
        zoom: f64,
    ) -> Vec<f32> {
        if points.len() < 2 {
            return Vec::new();
        }
        const MITER_LIMIT: f64 = 4.0;
        let pt = |i: usize| (points[i].0 * zoom + pan.0, points[i].1 * zoom + pan.1);
        let edge_normal = |i: usize| {
            let (x0, y0) = pt(i);
            let (x1, y1) = pt(i + 1);
            let dx = x1 - x0;
            let dy = y1 - y0;
            let len = (dx * dx + dy * dy).sqrt().max(1e-6);
            (-dy / len, dx / len)
        };
        let mut out = Vec::with_capacity(points.len() * 6);
        let mut prev_normal = edge_normal(0);
        for i in 0..points.len() {
            let (px, py) = pt(i);
            let (nx, ny, factor) = if i == 0 || i + 1 == points.len() {
                (prev_normal.0, prev_normal.1, 1.0)
            } else {
                let (inx, iny) = prev_normal;
                let (onx, ony) = edge_normal(i);
                prev_normal = (onx, ony);
                let bx = inx + onx;
                let by = iny + ony;
                let blen = (bx * bx + by * by).sqrt();
                if blen < 1e-3 {
                    (inx, iny, 1.0)
                } else {
                    let mx = bx / blen;
                    let my = by / blen;
                    let dot = mx * inx + my * iny;
                    let f = if dot.abs() < 1e-3 {
                        MITER_LIMIT
                    } else {
                        (1.0 / dot.abs()).min(MITER_LIMIT)
                    };
                    (mx, my, f)
                }
            };
            let off_x = nx * half_width * factor;
            let off_y = ny * half_width * factor;
            out.extend_from_slice(&[
                (px + off_x) as f32,
                (py + off_y) as f32,
                1.0,
                (px - off_x) as f32,
                (py - off_y) as f32,
                -1.0,
            ]);
        }
        out
    }

    #[test]
    fn smooth_matches_reference_exactly() {
        let input = [
            (0.0, 0.0),
            (10.0, 2.0),
            (25.0, 40.0),
            (26.0, 5.0),
            (100.0, 100.0),
        ];
        let mut a = Vec::new();
        let mut b = Vec::new();
        let got = smooth_stroke_into(&input, &mut a, &mut b);
        assert_eq!(got, reference_smooth(&input).as_slice());

        // Short inputs (< 3 points) are returned unchanged.
        assert_eq!(smooth_stroke_into(&input[..2], &mut a, &mut b), &input[..2]);
    }

    #[test]
    fn source_space_strip_matches_buffer_space_expansion() {
        // Includes gentle turns, sharp miter-clamped corners, and a 180-degree fold.
        let polyline = [
            (10.0, 20.0),
            (50.0, 20.0),
            (80.0, 45.0),
            (81.0, 10.0),
            (20.0, 10.0),
            (80.0, 10.0), // exact 180-degree reversal
            (120.0, 75.0),
        ];

        let mut tess = StrokeTessellator::default();
        let mut raw_strip = Vec::new();
        build_stroke_strip_into(&polyline, &mut raw_strip);

        for (pan, zoom, half_width) in [
            ((0.0, 0.0), 1.0, 2.0),
            ((-340.5, 128.25), 4.5, 4.0),
            ((1200.0, -800.0), 0.15, 2.0),
            ((-50000.0, -30000.0), 40.0, 6.0),
        ] {
            let expected = reference_buffer_strip(&polyline, half_width, pan, zoom);
            assert_eq!(
                raw_strip.len() / STROKE_FLOATS_PER_VERTEX,
                expected.len() / 3
            );
            for (v, exp) in raw_strip
                .as_chunks::<STROKE_FLOATS_PER_VERTEX>()
                .0
                .iter()
                .zip(expected.as_chunks::<3>().0)
            {
                // Replicate path.vert vertex transform in f32.
                let bx = v[0] * (zoom as f32) + (pan.0 as f32) + v[2] * (half_width as f32);
                let by = v[1] * (zoom as f32) + (pan.1 as f32) + v[3] * (half_width as f32);
                let side = v[4];
                assert!(
                    (bx - exp[0]).abs() < 1e-2,
                    "x mismatch: got {bx}, expected {}",
                    exp[0]
                );
                assert!(
                    (by - exp[1]).abs() < 1e-2,
                    "y mismatch: got {by}, expected {}",
                    exp[1]
                );
                assert_eq!(side, exp[2]);
            }
        }

        // End-to-end tessellate_into with degenerate lengths.
        tess.tessellate_into(&[], &mut raw_strip);
        assert!(raw_strip.is_empty());
        tess.tessellate_into(&[(1.0, 2.0)], &mut raw_strip);
        assert!(raw_strip.is_empty());
        tess.tessellate_into(&polyline, &mut raw_strip);
        assert_eq!(
            raw_strip.len(),
            polyline.len() * 8 * 2 * STROKE_FLOATS_PER_VERTEX
        );
    }
}
