/// Smooth a polyline with three rounds of Chaikin corner cutting. The
/// endpoints are kept in place.
pub(crate) fn smooth_stroke(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    if points.len() < 3 {
        return points.to_vec();
    }

    // Chaikin corner cutting. Each iteration cuts every corner by 25%/75%,
    // halving the wiggle amplitude and ~doubling the point count. Three
    // iterations approximates a quadratic B-spline and shaves residual
    // mouse noise down to ~1/8 of its input amplitude -- small enough to
    // disappear under the fragment AA band.
    //
    // Pre-size both ping-pong buffers to the final 8x growth so neither
    // grows during the iterations.
    let final_cap = points.len().saturating_mul(8);
    let mut a: Vec<(f64, f64)> = Vec::with_capacity(final_cap);
    let mut b: Vec<(f64, f64)> = Vec::with_capacity(final_cap);
    a.extend_from_slice(points);

    for _ in 0..3 {
        b.clear();
        b.push(a[0]);
        for pair in a.windows(2) {
            let (x0, y0) = pair[0];
            let (x1, y1) = pair[1];
            b.push((x0 * 0.75 + x1 * 0.25, y0 * 0.75 + y1 * 0.25));
            b.push((x0 * 0.25 + x1 * 0.75, y0 * 0.25 + y1 * 0.75));
        }
        b.push(*a.last().expect("len >= 3"));
        std::mem::swap(&mut a, &mut b);
    }

    a
}

/// Tessellate a polyline into a triangle-strip ribbon of constant
/// perpendicular `half_width`. Each polyline point produces two strip
/// vertices (one per edge) tagged with `side = +/-1`. Interior vertices use
/// a miter join, clamped to `MITER_LIMIT` to avoid spikes on sharp turns.
///
/// `transform` maps each source-space point into the coordinate system the
/// strip is emitted in (typically buffer pixels). Calling on-the-fly avoids
/// materializing a separate buffer-space `Vec`.
pub(crate) fn build_stroke_strip<F: Fn(f64, f64) -> (f64, f64)>(
    source_points: &[(f64, f64)],
    half_width: f64,
    transform: F,
) -> Vec<f32> {
    if source_points.len() < 2 {
        return Vec::new();
    }
    const MITER_LIMIT: f64 = 4.0;

    let n = source_points.len();

    let pt = |i: usize| {
        let (x, y) = source_points[i];
        transform(x, y)
    };

    // Left-hand perpendicular of the unit edge direction from pt(i) to pt(i+1).
    let edge_normal = |i: usize| -> (f64, f64) {
        let (x0, y0) = pt(i);
        let (x1, y1) = pt(i + 1);
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = (dx * dx + dy * dy).sqrt().max(1e-6);
        (-dy / len, dx / len)
    };

    let mut out = Vec::with_capacity(n * 6);
    // Each interior vertex only needs its incoming and outgoing edge normals,
    // so carry the previous one forward instead of precomputing them all.
    let mut prev_normal = edge_normal(0);

    for i in 0..n {
        let (px, py) = pt(i);
        let (nx, ny, factor) = if i == 0 || i + 1 == n {
            (prev_normal.0, prev_normal.1, 1.0)
        } else {
            let (inx, iny) = prev_normal;
            let (onx, ony) = edge_normal(i);
            prev_normal = (onx, ony);
            let bx = inx + onx;
            let by = iny + ony;
            let blen = (bx * bx + by * by).sqrt();
            if blen < 1e-3 {
                // Anti-parallel edges (a near-180deg fold): fall back to the
                // incoming normal so the strip stays continuous.
                (inx, iny, 1.0)
            } else {
                let mx = bx / blen;
                let my = by / blen;
                // |dot| = cos(theta/2); 1/|dot| is the miter extension that
                // keeps the strip the right perpendicular width across the
                // joint.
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
