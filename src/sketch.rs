//! Lines that look drawn by hand, as points to be joined by a smooth curve.

type Stroke = Vec<(f32, f32)>;

/// Room the handwritten word takes, in pixels.
pub const NEW_WIDTH: f32 = 38.0;

/// How far a line strays from the straight one, in pixels.
const WOBBLE: f32 = 1.6;
const STEP: f32 = 36.0;

/// One pen line around a rectangle, ending a little past where it began.
/// The same seed always gives the same line, so it does not flicker between frames.
pub fn frame(width: f32, height: f32, seed: u64) -> Stroke {
    let mut noise = Noise(seed);
    let corners = [
        (0.0, 0.0),
        (width, 0.0),
        (width, height),
        (0.0, height),
        (0.0, 0.0),
    ];
    let mut points = Vec::new();
    for side in corners.windows(2) {
        let ((x0, y0), (x1, y1)) = (side[0], side[1]);
        let steps = ((x1 - x0).hypot(y1 - y0) / STEP).ceil().max(3.0) as usize;
        for step in 0..steps {
            let t = step as f32 / steps as f32;
            points.push((
                x0 + (x1 - x0) * t + noise.next() * WOBBLE,
                y0 + (y1 - y0) * t + noise.next() * WOBBLE,
            ));
        }
    }
    points.push((noise.next() * WOBBLE, noise.next() * WOBBLE));
    points.push((width.min(48.0) / 3.0, -2.0 + noise.next() * WOBBLE));
    points
}

/// The strokes of "new!", slightly tilted. The baseline starts at y = 0.
pub fn new_word() -> impl Iterator<Item = Stroke> {
    const STROKES: [&[(f32, f32)]; 9] = [
        // n
        &[(0.0, -9.5), (0.6, -5.0), (0.8, 0.0)],
        &[
            (0.8, -4.5),
            (3.0, -9.0),
            (6.4, -9.6),
            (6.8, -4.0),
            (7.6, 0.0),
        ],
        // e
        &[
            (10.6, -4.6),
            (14.6, -5.0),
            (16.4, -8.4),
            (12.6, -11.0),
            (9.8, -5.0),
            (11.4, 0.8),
            (16.8, -1.6),
        ],
        // w
        &[(18.8, -9.2), (19.6, -4.0), (21.2, -0.2)],
        &[(21.2, -0.2), (22.6, -3.6), (23.6, -7.4)],
        &[(23.6, -7.4), (24.4, -3.4), (25.8, -0.2)],
        &[(25.8, -0.2), (27.6, -5.0), (28.6, -10.2)],
        // !
        &[(33.6, -13.0), (33.2, -8.0), (32.6, -4.2)],
        &[(32.2, -0.6), (32.3, -0.3), (32.4, 0.0)],
    ];
    let (sin, cos) = (-0.09_f32).sin_cos();
    STROKES.into_iter().map(move |stroke| {
        stroke
            .iter()
            .map(|(x, y)| (x * cos - y * sin, x * sin + y * cos))
            .collect()
    })
}

/// SplitMix64: enough for uneven lines, without a dependency.
struct Noise(u64);

impl Noise {
    /// The next value, from -1 to 1.
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (z >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_is_stable_and_stays_near_the_rectangle() {
        for (width, height) in [(24.0, 32.0), (160.0, 182.0), (1200.0, 40.0)] {
            for seed in 0..50 {
                let line = frame(width, height, seed);
                assert_eq!(line, frame(width, height, seed));
                for (x, y) in line {
                    assert!((-4.0..=width + 4.0).contains(&x), "{x} of {width}");
                    assert!((-4.0..=height + 4.0).contains(&y), "{y} of {height}");
                }
            }
        }
    }

    #[test]
    fn word_fits_its_width() {
        for (x, _) in new_word().flatten() {
            assert!((-2.0..=NEW_WIDTH).contains(&x), "{x}");
        }
    }
}
