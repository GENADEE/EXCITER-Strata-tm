//! Direct-form I biquad plus the two Butterworth sections a Linkwitz-Riley 4th-order crossover
//! is built from.
//!
//! The magnitude response helper [`Biquad::response_db`] is the only authority when it comes to
//! "what does this filter actually do": an analytic continuous-domain model diverges from the
//! bilinear-transformed digital filter by several dB at low frequencies (that mistake is documented
//! in the previous project's notes), so every filter claim in this crate is checked against the
//! coefficients themselves.

/// A coefficient set, normalised so that `a0 == 1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl Coeffs {
    /// Pass-through.
    pub const BYPASS: Coeffs = Coeffs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    /// Complex frequency response `(re, im)` at `f` Hz for a `fs` Hz sample rate.
    ///
    /// Magnitude alone cannot answer "how late does this filter arrive": the crossover is
    /// magnitude-complementary yet its summed output still carries a real phase, and that phase is
    /// the delay the whole graph adds on top of the look-ahead.
    pub fn response_cplx(&self, f: f64, fs: f64) -> (f64, f64) {
        let w = 2.0 * core::f64::consts::PI * f / fs;
        let (c, s) = (w.cos(), w.sin());
        // Re/Im of (b0 + b1 e^-jw + b2 e^-2jw) / (1 + a1 e^-jw + a2 e^-2jw)
        let nr = self.b0 + self.b1 * c + self.b2 * (2.0 * c * c - 1.0);
        let ni = -(self.b1 * s + self.b2 * 2.0 * c * s);
        let dr = 1.0 + self.a1 * c + self.a2 * (2.0 * c * c - 1.0);
        let di = -(self.a1 * s + self.a2 * 2.0 * c * s);
        let d = (dr * dr + di * di).max(1e-30);
        ((nr * dr + ni * di) / d, (ni * dr - nr * di) / d)
    }

    /// Squared magnitude response at `f` Hz for a `fs` Hz sample rate.
    pub fn response_sq(&self, f: f64, fs: f64) -> f64 {
        let (re, im) = self.response_cplx(f, fs);
        re * re + im * im
    }

    /// Magnitude response in dB at `f` Hz.
    pub fn response_db(&self, f: f64, fs: f64) -> f64 {
        10.0 * self.response_sq(f, fs).max(1e-30).log10()
    }
}

/// A single second-order section with its own state.
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    c: Coeffs,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Default for Biquad {
    fn default() -> Self {
        Self::new()
    }
}

impl Biquad {
    pub fn new() -> Self {
        Self { c: Coeffs::BYPASS, x1: 0.0, x2: 0.0, y1: 0.0, y2: 0.0 }
    }

    #[inline]
    pub fn process(&mut self, x: f64) -> f64 {
        let y = self.c.b0 * x + self.c.b1 * self.x1 + self.c.b2 * self.x2
            - self.c.a1 * self.y1 - self.c.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    #[inline]
    pub fn set_coeffs(&mut self, c: Coeffs) {
        self.c = c;
    }

    #[inline]
    pub fn coeffs(&self) -> Coeffs {
        self.c
    }

    #[inline]
    pub fn response_db(&self, f: f64, fs: f64) -> f64 {
        self.c.response_db(f, fs)
    }

    /// Clears the state, leaving the coefficients alone.
    pub fn reset(&mut self) {
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.y1 = 0.0;
        self.y2 = 0.0;
    }
}

/// Clamps a cutoff to the range the design formulas accept.
fn clamp_fc(fc: f64, fs: f64) -> f64 {
    let nyq = fs * 0.5;
    if !(fc.is_finite()) || fc <= 0.0 {
        0.0
    } else if fc >= nyq * 0.999 {
        nyq * 0.999
    } else {
        fc
    }
}

/// Second-order Butterworth low-pass (Q = 1/sqrt(2)), bilinear transformed.
///
/// A cutoff at or below zero gives a muted section, at/above Nyquist a pass-through, so the
/// crossover can be configured with degenerate split frequencies without producing NaNs.
pub fn butterworth_lp2(fc: f64, fs: f64) -> Coeffs {
    let fc = clamp_fc(fc, fs);
    if fc <= 0.0 {
        return Coeffs { b0: 0.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };
    }
    let w = 2.0 * core::f64::consts::PI * fc / fs;
    let (sn, cs) = (w.sin(), w.cos());
    let alpha = sn / (2.0f64.sqrt());
    let a0 = 1.0 + alpha;
    Coeffs {
        b0: ((1.0 - cs) * 0.5) / a0,
        b1: (1.0 - cs) / a0,
        b2: ((1.0 - cs) * 0.5) / a0,
        a1: (-2.0 * cs) / a0,
        a2: (1.0 - alpha) / a0,
    }
}

/// Second-order Butterworth high-pass (Q = 1/sqrt(2)), bilinear transformed.
pub fn butterworth_hp2(fc: f64, fs: f64) -> Coeffs {
    let fc = clamp_fc(fc, fs);
    if fc <= 0.0 {
        return Coeffs::BYPASS;
    }
    let w = 2.0 * core::f64::consts::PI * fc / fs;
    let (sn, cs) = (w.sin(), w.cos());
    let alpha = sn / (2.0f64.sqrt());
    let a0 = 1.0 + alpha;
    Coeffs {
        b0: ((1.0 + cs) * 0.5) / a0,
        b1: (-(1.0 + cs)) / a0,
        b2: ((1.0 + cs) * 0.5) / a0,
        a1: (-2.0 * cs) / a0,
        a2: (1.0 - alpha) / a0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f64 = 48_000.0;

    #[test]
    fn butterworth_lp2_is_flat_in_passband_and_down_at_cutoff() {
        let lp = butterworth_lp2(1000.0, FS);
        assert!((lp.response_db(100.0, FS)).abs() < 0.01);
        // Butterworth 2nd order: -3.01 dB exactly at fc.
        assert!((lp.response_db(1000.0, FS) + 3.01).abs() < 0.02);
        assert!(lp.response_db(8000.0, FS) < -18.0);
    }

    #[test]
    fn butterworth_hp2_is_the_complement_of_lp2() {
        let lp = butterworth_lp2(1000.0, FS);
        let hp = butterworth_hp2(1000.0, FS);
        for &f in &[60.0, 250.0, 1000.0, 4000.0, 18000.0] {
            let sum = lp.response_sq(f, FS) + hp.response_sq(f, FS);
            assert!((sum - 1.0).abs() < 1e-6, "power complement broken at {f}: {sum}");
        }
    }

    #[test]
    fn degenerate_cutoffs_do_not_produce_nan() {
        for fc in [0.0, -5.0, f64::NAN, 1e9, 30_000.0] {
            for c in [butterworth_lp2(fc, FS), butterworth_hp2(fc, FS)] {
                let mut bq = Biquad::new();
                bq.set_coeffs(c);
                let y = bq.process(1.0);
                assert!(y.is_finite(), "non-finite output for fc={fc}");
            }
        }
    }

    #[test]
    fn biquad_state_is_reset() {
        let mut bq = Biquad::new();
        bq.set_coeffs(butterworth_lp2(1000.0, FS));
        for _ in 0..64 {
            bq.process(1.0);
        }
        bq.reset();
        assert_eq!(bq.process(0.0), 0.0);
    }
}
