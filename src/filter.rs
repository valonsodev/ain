/// 2D One Euro filter (Casiez et al., 2012): an adaptive low-pass filter
/// that smooths slow, jittery input heavily and fast input lightly.
pub(crate) struct OneEuroFilter {
    min_cutoff: f64,
    beta: f64,
    d_cutoff: f64,
    prev: Option<OneEuroState>,
}

struct OneEuroState {
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    time_ms: u32,
}

impl OneEuroFilter {
    pub(crate) fn new(min_cutoff: f64, beta: f64, d_cutoff: f64) -> Self {
        Self {
            min_cutoff,
            beta,
            d_cutoff,
            prev: None,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.prev = None;
    }

    pub(crate) fn filter(&mut self, x: f64, y: f64, time_ms: u32) -> (f64, f64) {
        let Some(prev) = self.prev.as_ref() else {
            self.prev = Some(OneEuroState {
                x,
                y,
                dx: 0.0,
                dy: 0.0,
                time_ms,
            });
            return (x, y);
        };

        // u32 ms wraps every ~49 days; wrapping_sub handles the rollover.
        // Clamp dt to [1ms, 1s] so a stale timestamp can't blow up `alpha`.
        let dt = ((time_ms.wrapping_sub(prev.time_ms) as f64) / 1000.0).clamp(1e-3, 1.0);

        let raw_dx = (x - prev.x) / dt;
        let raw_dy = (y - prev.y) / dt;

        let a_d = smoothing_factor(dt, self.d_cutoff);
        let edx = a_d * raw_dx + (1.0 - a_d) * prev.dx;
        let edy = a_d * raw_dy + (1.0 - a_d) * prev.dy;

        let speed = (edx * edx + edy * edy).sqrt();
        let cutoff = self.min_cutoff + self.beta * speed;
        let a = smoothing_factor(dt, cutoff);
        let ex = a * x + (1.0 - a) * prev.x;
        let ey = a * y + (1.0 - a) * prev.y;

        self.prev = Some(OneEuroState {
            x: ex,
            y: ey,
            dx: edx,
            dy: edy,
            time_ms,
        });
        (ex, ey)
    }
}

fn smoothing_factor(dt: f64, cutoff: f64) -> f64 {
    let r = 2.0 * std::f64::consts::PI * cutoff * dt;
    r / (r + 1.0)
}
