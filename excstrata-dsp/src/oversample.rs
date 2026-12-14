//! Halfband FIR oversampling and true-peak detection.
//!
//! A halfband filter has every other coefficient equal to zero except the centre tap, which is 1.
//! That makes the interpolate/decimate pair built from it a *pure delay*: the cascade is exactly
//! flat in magnitude, so the oversampling chain itself colours nothing and the latency is a known
//! integer. The tests below measure exactly that — a windowed-sinc "lowpass" that is not a true
//! halfband would show up as a droop or as residue around the impulse.
//!
//! Structure: `factor = 2^stages`, each stage is one 2x interpolate / 2x decimate pair using the
//! same `4k+1`-tap halfband kernel (`M = 2k`, `h[M] = 1`, odd taps Kaiser-windowed). This mirrors
//! what the A.O.M. G3 teardown found (polyphase FIR, up to 32x) without copying it.
//!
//! Two details that the first cut got wrong, and that the tests now pin down:
//!
//! * **The decimator is scaled by 0.5.** The kernel has gain 2 in its passband (`h[M] = 1`, so
//!   `H(0) = 1 + 2*sum(g) = 2`). Interpolating with it is correct — zero-stuffing halves the
//!   amplitude, the gain-2 filter restores it — but decimating is *not*: filtering a bandlimited
//!   signal and then dropping every other sample keeps the amplitude, so the same gain-2 kernel
//!   doubles it again. One pair built from the raw kernel therefore has gain 2 (+6.02 dB), and a
//!   cascade compounds it. The decimator multiplies by 0.5, which is the same kernel with its
//!   centre tap at 0.5.
//! * **The decimator is aligned causally.** Its centre tap lands on the output sample, so it reads
//!   only samples at or before `2n - 1` of its input. That costs `2k` samples of delay per stage
//!   but it never reads past the end of a block, so a block boundary cannot bend the response.
//!
//! The composite of one pair is `C(f) = (H(f)^2 + H(f + fs/2)^2) / 4` (with the 0.5 folded in),
//! which is exactly flat for an ideal halfband and droops only where the two copies overlap — that
//! is inside the kernel's transition band, so the kernel length is chosen to keep that band above
//! the audio range (see `KERNEL_K`).

use std::f64::consts::PI;

/// Kaiser window I0(beta*sqrt(1-x^2)) / I0(beta).
fn kaiser(beta: f64, x: f64) -> f64 {
    fn bessel(v: f64) -> f64 {
        let mut sum = 1.0f64;
        let mut term = 1.0f64;
        for k in 1..40 {
            term *= v * v / (k as f64 * k as f64);
            sum += term;
            if term < 1e-18 * sum {
                break;
            }
        }
        sum
    }
    let x = x.clamp(0.0, 1.0);
    bessel(beta * (1.0 - x * x).sqrt()) / bessel(beta)
}

/// Odd halfband taps `g[i] = h[M + 2i + 1]`, `i = 0..k-1`, for a `4k+1`-tap kernel.
///
/// The centre tap stays exactly 1.0 and every other even tap stays exactly 0.0 — that is what keeps
/// the interpolate/decimate cascade flat, so the window is applied to the odd taps only. The taps
/// are then scaled so `sum(g) == 0.5`, which makes the kernel's DC gain exactly 2 and the DC gain of
/// an up/down pair exactly 1. Without that scaling the window would shave a little off `H(0)` and
/// every stage would quietly change the level.
pub fn halfband_g(k: usize, beta: f64) -> Vec<f64> {
    let m = 2 * k;
    let mut g = Vec::with_capacity(k);
    for i in 0..k {
        let j = 2 * i + 1;
        // Ideal halfband: h[j] = 2*sin(pi*j/2)/(pi*j), with h[0] = 1 and every other even tap 0.
        let ideal = 2.0 * (PI * j as f64 * 0.5).sin() / (PI * j as f64);
        g.push(ideal * kaiser(beta, j as f64 / m as f64));
    }
    let sum: f64 = g.iter().sum();
    for v in g.iter_mut() {
        *v /= 2.0 * sum;
    }
    g
}

/// Halfband kernel per stage: `4k+1 = 129` taps, Kaiser beta 7 (~72 dB stopband).
///
/// Two constraints set `k`:
///
/// * The first stage runs at `2*fs` with its cutoff at `fs/2`, and the composite of a pair squares
///   the response, so the passband edge is where the transition band starts. A Kaiser beta-7 kernel
///   has a transition of `(A - 7.95) / (14.36 * 2k)` cycles per sample at the *oversampled* rate:
///   `k = 16` measured 0.26 dB down at 20 kHz (edge near 20.6 kHz), `k = 32` puts the edge near
///   22.3 kHz and the audio band stays flat. A 25-tap kernel (the first cut) put the edge near
///   17 kHz and ate 5 dB of the top octave.
/// * `2k` must divide by `2^(stages-1)` so every stage's delay is a whole number of input samples:
///   with `k = 32` the six factors give 64, 96, 128, 144, 152, 156 samples. A kernel whose `2k` is
///   not divisible that far makes the cascade a *fractional* delay, and the impulse test would have
///   no single sample to land on.
const KERNEL_K: usize = 32;
const KAISER_BETA: f64 = 7.0;

/// One 2x interpolation stage: `hist` holds the previous `2k` input samples, oldest first.
fn up_stage(hist: &mut [f64], src: &[f64], dst: &mut [f64], g: &[f64], k: usize, m: usize) {
    let at = |j: isize| -> f64 {
        if j < 0 {
            hist[(m as isize + j) as usize]
        } else {
            src[j as usize]
        }
    };
    for n in 0..src.len() {
        let base = n as isize - k as isize;
        dst[2 * n] = at(base);
        let mut acc = 0.0f64;
        for i in 0..k {
            acc += g[i] * (at(base - i as isize) + at(base + i as isize + 1));
        }
        dst[2 * n + 1] = acc;
    }
    roll(hist, src);
}

/// One 2x decimation stage: `hist` holds the previous `4k` input samples, oldest first.
///
/// The kernel's centre tap is placed on the output sample (`c = 2n - 2k` in this block's input), so
/// the stage is causal: it reads at most `4k-1` samples back and never past the end of the block.
/// The `0.5` is the decimator half of the pair — see the module docs.
fn down_stage(hist: &mut [f64], src: &[f64], dst: &mut [f64], g: &[f64], k: usize) {
    let hl = hist.len() as isize;
    let at = |j: isize| -> f64 {
        if j < 0 {
            hist[(hl + j) as usize]
        } else {
            src[j as usize]
        }
    };
    let centre = 2 * k as isize;
    for n in 0..dst.len() {
        let c = 2 * n as isize - centre;
        let mut acc = at(c);
        for i in 0..k {
            let o = 2 * i as isize + 1;
            acc += g[i] * (at(c - o) + at(c + o));
        }
        dst[n] = acc * 0.5;
    }
    roll(hist, src);
}

fn roll(hist: &mut [f64], src: &[f64]) {
    let hl = hist.len();
    let keep = hl.min(src.len());
    if keep == 0 {
        return;
    }
    hist.copy_within(hl - keep.., 0);
    hist[hl - keep..].copy_from_slice(&src[src.len() - keep..]);
}

/// Per-stream filter state. The buffers live here so the caller can hold two streams' upsampled
/// data at the same time (the limiter needs the audio path and the detector path at once).
struct Stream {
    hist_up: Vec<Vec<f64>>,
    hist_down: Vec<Vec<f64>>,
    a: Vec<f64>,
    b: Vec<f64>,
    /// Scratch for the tail of a stage's input, which an in-place expansion would otherwise
    /// overwrite before the stage history can be rolled.
    tail: Vec<f64>,
}

/// Cascaded halfband oversampler, `1x` to `32x`, with independent state per stream.
pub struct Oversampler {
    stages: usize,
    k: usize,
    m: usize,
    g: Vec<f64>,
    streams: Vec<Stream>,
    max_block: usize,
}

impl Oversampler {
    pub fn new(streams: usize, max_block: usize) -> Self {
        let k = KERNEL_K;
        let m = 2 * k;
        Self {
            stages: 0,
            k,
            m,
            g: halfband_g(k, KAISER_BETA),
            streams: (0..streams)
                .map(|_| Stream {
                    hist_up: (0..5).map(|_| vec![0.0; m]).collect(),
                    hist_down: (0..5).map(|_| vec![0.0; 2 * m]).collect(),
                    a: vec![0.0; max_block * 32],
                    b: vec![0.0; max_block * 16],
                    tail: vec![0.0; 2 * KERNEL_K],
                })
                .collect(),
            max_block,
        }
    }

    /// Applies `1, 2, 4, 8, 16, 32` (anything else is clamped) and returns the factor in use.
    pub fn set_factor(&mut self, factor: usize) -> usize {
        let stages = match factor {
            0 | 1 => 0,
            2 => 1,
            4 => 2,
            8 => 3,
            16 => 4,
            _ => 5,
        };
        if stages != self.stages {
            self.stages = stages;
            self.reset();
        }
        crate::OVERSAMPLE_FACTORS[stages]
    }

    #[inline]
    pub fn factor(&self) -> usize {
        crate::OVERSAMPLE_FACTORS[self.stages]
    }

    #[inline]
    pub fn stages(&self) -> usize {
        self.stages
    }

    /// Filter delay in input samples, summed over the active stages. Each stage delays `2k` samples
    /// at *its own* input rate, which is `2^stage` times the input rate, so stage `s` contributes
    /// `2k / 2^s` input samples (`KERNEL_K` is chosen so that stays whole). Used for reporting
    /// latency to the host.
    pub fn delay_samples(&self) -> usize {
        let mut d = 0usize;
        for s in 0..self.stages {
            d += (2 * self.k) >> s;
        }
        d
    }

    /// Upsamples `src` into `dst` (`dst.len() >= src.len() * factor`) and returns the upsampled
    /// length. Intermediate stages run inside the stream's scratch buffers.
    pub fn upsample_into(&mut self, stream: usize, src: &[f64], dst: &mut [f64]) -> usize {
        debug_assert!(src.len() <= self.max_block);
        let stages = self.stages;
        if stages == 0 {
            dst[..src.len()].copy_from_slice(src);
            return src.len();
        }
        let g = &self.g;
        let (k, m) = (self.k, self.m);
        let s = &mut self.streams[stream];
        // Stage 0: src -> a.
        let first = src.len() * 2;
        up_stage(&mut s.hist_up[0], src, &mut s.a[..first], g, k, m);
        // Middle and final stages: in-place expansion inside `a`. Safe because walking the block
        // backwards keeps every write ahead of the region still to be read.
        let mut len = first;
        for st in 1..stages {
            let out = len * 2;
            up_stage_in_place(&mut s.a, len, g, k, m, &mut s.hist_up[st], &mut s.tail);
            len = out;
        }
        dst[..len].copy_from_slice(&s.a[..len]);
        len
    }

    /// Downsamples `src` (the caller's upsampled buffer, possibly modified by the limiter) into
    /// `dst` (`dst.len() == src.len() / factor`).
    ///
    /// The stages are unrolled instead of looped: each stage reads one scratch buffer and writes
    /// the other, which is what lets the borrow checker see that the buffers never overlap.
    pub fn downsample_into(&mut self, stream: usize, src: &[f64], dst: &mut [f64]) {
        let stages = self.stages;
        if stages == 0 {
            let n = src.len().min(dst.len());
            dst[..n].copy_from_slice(&src[..n]);
            return;
        }
        let g = &self.g;
        let k = self.k;
        let s = &mut self.streams[stream];
        let l0 = src.len();
        match stages {
            1 => down_stage(&mut s.hist_down[0], src, dst, g, k),
            2 => {
                let l1 = l0 / 2;
                down_stage(&mut s.hist_down[0], src, &mut s.b[..l1], g, k);
                down_stage(&mut s.hist_down[1], &s.b[..l1], dst, g, k);
            }
            3 => {
                let l1 = l0 / 2;
                let l2 = l1 / 2;
                down_stage(&mut s.hist_down[0], src, &mut s.b[..l1], g, k);
                down_stage(&mut s.hist_down[1], &s.b[..l1], &mut s.a[..l2], g, k);
                down_stage(&mut s.hist_down[2], &s.a[..l2], dst, g, k);
            }
            4 => {
                let l1 = l0 / 2;
                let l2 = l1 / 2;
                let l3 = l2 / 2;
                down_stage(&mut s.hist_down[0], src, &mut s.b[..l1], g, k);
                down_stage(&mut s.hist_down[1], &s.b[..l1], &mut s.a[..l2], g, k);
                down_stage(&mut s.hist_down[2], &s.a[..l2], &mut s.b[..l3], g, k);
                down_stage(&mut s.hist_down[3], &s.b[..l3], dst, g, k);
            }
            _ => {
                let l1 = l0 / 2;
                let l2 = l1 / 2;
                let l3 = l2 / 2;
                let l4 = l3 / 2;
                down_stage(&mut s.hist_down[0], src, &mut s.b[..l1], g, k);
                down_stage(&mut s.hist_down[1], &s.b[..l1], &mut s.a[..l2], g, k);
                down_stage(&mut s.hist_down[2], &s.a[..l2], &mut s.b[..l3], g, k);
                down_stage(&mut s.hist_down[3], &s.b[..l3], &mut s.a[..l4], g, k);
                down_stage(&mut s.hist_down[4], &s.a[..l4], dst, g, k);
            }
        }
    }

    pub fn reset(&mut self) {
        for s in self.streams.iter_mut() {
            for h in s.hist_up.iter_mut().chain(s.hist_down.iter_mut()) {
                h.fill(0.0);
            }
            s.a.fill(0.0);
            s.b.fill(0.0);
        }
    }
}

/// Reads `cur[j]`, falling back to the saved history for indices before the block.
#[inline]
fn sample_at(cur: &[f64], hist: &[f64], m: usize, j: isize) -> f64 {
    if j < 0 {
        hist[(m as isize + j) as usize]
    } else {
        cur[j as usize]
    }
}

/// In-place 2x expansion of `buf[0..in_len]` into `buf[0..2*in_len]`, walking the block backwards
/// so the write cursor never overtakes the unread input.
fn up_stage_in_place(
    buf: &mut [f64],
    in_len: usize,
    g: &[f64],
    k: usize,
    m: usize,
    hist: &mut [f64],
    tail: &mut [f64],
) {
    // The expansion overwrites the low end of the buffer, so the samples this stage's history needs
    // are saved first.
    let hl = hist.len();
    let keep = hl.min(in_len);
    tail[..keep].copy_from_slice(&buf[in_len - keep..in_len]);

    for n in (0..in_len).rev() {
        let base = n as isize - k as isize;
        let even = sample_at(buf, hist, m, base);
        let mut acc = 0.0f64;
        for i in 0..k {
            acc += g[i]
                * (sample_at(buf, hist, m, base - i as isize)
                    + sample_at(buf, hist, m, base + i as isize + 1));
        }
        buf[2 * n] = even;
        buf[2 * n + 1] = acc;
    }
    hist.copy_within(hl - keep.., 0);
    hist[hl - keep..].copy_from_slice(&tail[..keep]);
}

/// Streaming 4x true-peak estimator: a polyphase interpolator plus a running maximum.
///
/// Sample-accurate peak meters miss intersample peaks by up to ~3 dB for signals near Nyquist, so
/// the ceiling the plugin enforces would not be the ceiling that shows up on a BS.1770-style meter.
pub struct TruePeakMeter {
    taps: Vec<f64>,
    phases: usize,
    taps_per_phase: usize,
    hist: Vec<f64>,
    write: usize,
    mask: usize,
    peak: f64,
}

/// 4x polyphase interpolator: 256 taps (64 per phase), Kaiser beta 8 (~81 dB stopband).
///
/// The interpolator's own passband edge has to clear the audio band as well, or the meter under-reads
/// peaks near 20 kHz: at 4x the transition is `(A - 7.95) / (14.36 * taps)` cycles per sample of the
/// oversampled grid, which with 16 taps per phase lands near 18 kHz. 64 taps per phase puts it near
/// 22 kHz.
const TP_PHASES: usize = 4;
const TP_TAPS_PER_PHASE: usize = 64;

impl TruePeakMeter {
    pub fn new() -> Self {
        // A 4x interpolator: an ideal lowpass with cutoff at the original Nyquist (a quarter of the
        // upsampled grid), windowed, and scaled so each polyphase branch sums to 1 and DC passes
        // through unchanged. Writing that out: the tap for upsampled-grid offset `j` is
        // `sin(pi*j/4)/(pi*j/4)`, i.e. `sinc(j/4)`. (The first cut used `sin(pi*j/2)/(pi*j)*4`,
        // which is a *2x* interpolator: it put the cutoff at the upsampled Nyquist instead of at a
        // quarter of it, and read 4.65 dB high on a 1 kHz tone.)
        //
        // Taps are stored phase-major: phase `p` uses `taps[4s + p]` with `s` counting samples back
        // from the newest one. The tap centre is put on a whole tap (`4 * taps_per_phase`, not the
        // array's own centre at 127.5) so the four phases land on offsets 0, 1/4, 1/2, 3/4 of a
        // sample: phase 0 then reproduces the input samples themselves, and the meter can never read
        // below the sample peak. With the array centre the grid sits half a tap off, which measured
        // 0.17 dB *under* the true peak for a tone at fs/4. That also means no tap lands on `j = 0`
        // by accident except the one that is meant to, and the `0/0` case is handled anyway.
        let l = TP_PHASES * TP_TAPS_PER_PHASE;
        let centre = (TP_TAPS_PER_PHASE * 2) as f64;
        let mut taps = vec![0.0f64; l];
        for i in 0..l {
            let j = i as f64 - centre;
            let x = PI * j * 0.25;
            let h = if j == 0.0 { 1.0 } else { x.sin() / x };
            let w = kaiser(8.0, j.abs() / (l as f64 * 0.5));
            taps[i] = h * w;
        }
        // Truncating the sinc and windowing it leaves each phase branch with a DC gain a little off
        // unity, which shows up as the meter reading wrong on slow material. Normalising each branch
        // makes DC and the low end exact, and costs nothing.
        for p in 0..TP_PHASES {
            let sum: f64 = (0..TP_TAPS_PER_PHASE).map(|s| taps[4 * s + p]).sum();
            for s in 0..TP_TAPS_PER_PHASE {
                taps[4 * s + p] /= sum;
            }
        }
        let cap = (TP_TAPS_PER_PHASE * 4).next_power_of_two();
        Self {
            taps,
            phases: TP_PHASES,
            taps_per_phase: TP_TAPS_PER_PHASE,
            hist: vec![0.0; cap],
            write: 0,
            mask: cap - 1,
            peak: 0.0,
        }
    }

    /// Feeds one input sample and updates the running peak.
    #[inline]
    pub fn observe(&mut self, x: f64) {
        self.hist[self.write] = x;
        self.write = (self.write + 1) & self.mask;
        let tpp = self.taps_per_phase;
        // `write` now points at the next free slot, so the sample just pushed sits at write-1 and
        // the sample `back` inputs earlier at (write + mask - back). Phase p evaluates the
        // interpolator `p/4` of a sample past that filter centre, so tap `s` of phase `p` multiplies
        // the input sample `s` back — reversing the two (the first cut paired tap s with sample
        // tpp-1-s) time-reverses every polyphase branch, and the branches are not symmetric.
        for p in 0..self.phases {
            let mut acc = 0.0f64;
            for s in 0..tpp {
                let v = self.hist[(self.write + self.mask - s) & self.mask];
                acc += self.taps[4 * s + p] * v;
            }
            let a = acc.abs();
            if a > self.peak {
                self.peak = a;
            }
        }
    }

    /// Peak in dB over everything observed since the last `take()`.
    pub fn peak_db(&self) -> f64 {
        crate::to_db(self.peak)
    }

    /// Reads the peak and clears it (one metering period).
    pub fn take(&mut self) -> f64 {
        let p = self.peak;
        self.peak = 0.0;
        p
    }

    pub fn reset(&mut self) {
        self.hist.fill(0.0);
        self.write = 0;
        self.peak = 0.0;
    }
}

impl Default for TruePeakMeter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs one 2x interpolate / 2x decimate pair over a whole block with empty history.
    fn pair(src: &[f64]) -> Vec<f64> {
        let g = halfband_g(KERNEL_K, KAISER_BETA);
        let m = 2 * KERNEL_K;
        let mut hist_up = vec![0.0; m];
        let mut up = vec![0.0f64; 2 * src.len()];
        up_stage(&mut hist_up, src, &mut up, &g, KERNEL_K, m);
        let mut hist_dn = vec![0.0; 2 * m];
        let mut dst = vec![0.0f64; src.len()];
        down_stage(&mut hist_dn, &up, &mut dst, &g, KERNEL_K);
        dst
    }

    #[test]
    fn halfband_kernel_has_the_halfband_property() {
        let g = halfband_g(KERNEL_K, KAISER_BETA);
        assert_eq!(g.len(), KERNEL_K);
        for i in 0..g.len() {
            let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
            assert!(g[i] * sign > 0.0, "tap {i} has the wrong sign: {}", g[i]);
            if i > 0 {
                assert!(g[i].abs() < g[i - 1].abs());
            }
        }
        // The scaling that makes H(0) exactly 2.
        let sum: f64 = g.iter().sum();
        assert!((sum - 0.5).abs() < 1e-12, "sum(g) = {sum}");
    }

    #[test]
    fn single_stage_cascade_is_a_pure_delay() {
        let n = 256usize;
        let mut src = vec![0.0f64; n];
        src[10] = 1.0;
        let dst = pair(&src);
        let want = 10 + 2 * KERNEL_K;
        let peak = (0..n)
            .max_by(|a, b| dst[*a].abs().partial_cmp(&dst[*b].abs()).unwrap())
            .unwrap();
        assert_eq!(peak, want, "delay is not the reported one");
        // The peak is a little under 1 because the pair's passband edge (22.3 kHz at 48 kHz) is
        // below Nyquist, and an impulse has content all the way up there. The audio-band level is
        // what `cascade_is_flat_across_the_audio_band` checks.
        assert!((dst[want] - 1.0).abs() < 0.05, "delayed impulse {}", dst[want]);
        // 0.021 measured: the pre/post ringing of that same band edge, -33.7 dB below the main
        // lobe. It is the filter's shape, not a reconstruction error - a longer kernel shrinks it.
        let worst = (0..n)
            .filter(|i| *i != want)
            .map(|i| dst[i].abs())
            .fold(0.0f64, f64::max);
        assert!(worst < 0.03, "cascade is not perfect reconstruction: {worst}");
        // Whatever the impulse response looks like, its sum is the DC gain, and that must be 1.
        let dc: f64 = dst.iter().sum();
        assert!((dc - 1.0).abs() < 1e-9, "DC gain {dc}");
    }

    #[test]
    fn oversampler_cascade_is_a_pure_delay_at_every_factor() {
        for factor in [1usize, 2, 4, 8, 16, 32] {
            let mut os = Oversampler::new(1, 256);
            let applied = os.set_factor(factor);
            assert_eq!(applied, factor);
            let n = 256usize;
            let mut src = vec![0.0f64; n];
            src[10] = 1.0;
            let mut up = vec![0.0f64; n * 32];
            let len = os.upsample_into(0, &src, &mut up);
            assert_eq!(len, n * factor);
            let mut dst = vec![0.0f64; n];
            os.downsample_into(0, &up[..len], &mut dst);
            let want = 10 + os.delay_samples();
            assert!(want < n, "delay {want} runs past the block at {factor}x");
            let peak = (0..n)
                .max_by(|a, b| dst[*a].abs().partial_cmp(&dst[*b].abs()).unwrap())
                .unwrap();
            assert_eq!(peak, want, "{factor}x: delay is not the reported one");
            assert!((dst[want] - 1.0).abs() < 0.05, "{factor}x: impulse {}", dst[want]);
            let worst = (0..n)
                .filter(|i| *i != want)
                .map(|i| dst[i].abs())
                .fold(0.0f64, f64::max);
            assert!(worst < 0.03, "{factor}x: residue {worst}");
            let dc: f64 = dst.iter().sum();
            assert!((dc - 1.0).abs() < 1e-9, "{factor}x: DC gain {dc}");
        }
    }

    #[test]
    fn cascade_is_flat_across_the_audio_band() {
        // The pair's response is (H(f)^2 + H(f+fs/2)^2)/4, so it is flat only where the kernel's
        // transition band does not reach back into the audio band. This is the test that says
        // whether KERNEL_K is long enough: at 48 kHz the passband must stay flat to 20 kHz.
        //
        // Level is measured as a peak, not a quadrature sum: a quadrature sum over a window that is
        // not a whole number of cycles leaks enough at 100 Hz to look like a 0.4 dB droop.
        let fs = 48_000.0f64;
        let n = 12_000usize;
        for &f in &[
            20.0f64, 50.0, 100.0, 1000.0, 5000.0, 10000.0, 15000.0, 20000.0,
        ] {
            let src: Vec<f64> = (0..n)
                .map(|i| (2.0 * PI * f * i as f64 / fs).sin())
                .collect();
            let out = pair(&src);
            // Second half only: the filters need their history to fill.
            let a = out[n / 2..].iter().map(|v| v.abs()).fold(0.0f64, f64::max);
            let b = src[n / 2..].iter().map(|v| v.abs()).fold(0.0f64, f64::max);
            let db = 20.0 * (a / b).log10();
            assert!(db.abs() < 0.02, "cascade changes {f} Hz by {db:+.3} dB");
        }
    }

    #[test]
    fn images_are_rejected() {
        // A tone's image sits at `2*fs - f` on the 2x grid, which is the *same* discrete frequency as
        // the tone itself, so comparing the two DFT bins measures nothing (that was the first cut's
        // mistake). What the interpolator has to do is reconstruct the band-limited waveform: feed a
        // tone, upsample it, and compare the inserted samples with the analytic sine.
        let g = halfband_g(KERNEL_K, KAISER_BETA);
        let m = 2 * KERNEL_K;
        let fs = 48_000.0f64;
        let n = 512usize;
        let mut worst = 0.0f64;
        for &f in &[1000.0, 10_000.0, 20_000.0] {
            let w = 2.0 * PI * f / fs;
            let src: Vec<f64> = (0..n).map(|i| (w * i as f64).sin()).collect();
            let mut hist = vec![0.0; m];
            let mut up = vec![0.0f64; 2 * n];
            up_stage(&mut hist, &src, &mut up, &g, KERNEL_K, m);
            // The stage delays the waveform by 2k upsampled samples, so the value expected at
            // upsampled index i is the analytic sine at (i - 2k)/2 input samples.
            let delay = 2 * KERNEL_K;
            for i in (1..2 * n).step_by(2) {
                if i < n {
                    continue; // still inside the fill-in
                }
                let want = (w * (i as f64 - delay as f64) * 0.5).sin();
                worst = worst.max((up[i] - want).abs());
            }
        }
        let db = 20.0 * worst.log10();
        assert!(db < -70.0, "interpolation error only {db:.1} dB below the signal");
    }

    #[test]
    fn true_peak_sees_the_intersample_peak() {
        // A quarter-Nyquist sine at a 45 degree phase: every sample is +-0.707, but the band-limited
        // waveform peaks at 1.0. A sample-accurate meter would report -3.01 dB and lie.
        let fs = 48_000.0f64;
        let mut tp = TruePeakMeter::new();
        let value = |n: usize| (2.0 * PI * fs * 0.25 * n as f64 / fs + PI / 4.0).sin();
        let mut sample_peak = 0.0f64;
        for n in 0..2048 {
            tp.observe(value(n));
        }
        tp.take();
        for n in 2048..4096 {
            sample_peak = sample_peak.max(value(n).abs());
            tp.observe(value(n));
        }
        let tp_db = tp.peak_db();
        let sp_db = crate::to_db(sample_peak);
        assert!((sp_db + 3.01).abs() < 0.05, "sample peak {sp_db} dB, expected -3.01");
        assert!(tp_db > -0.3 && tp_db < 0.1, "true peak {tp_db:.2} dB, expected ~0 dB");
    }

    #[test]
    fn true_peak_sees_the_intersample_peak_at_eighth_nyquist() {
        // fs/8 with an eighth-sample phase offset: the sample grid is locked half way between the
        // waveform's peaks, so it reads 0.69 dB low forever.
        let fs = 48_000.0f64;
        let mut tp = TruePeakMeter::new();
        let value = |n: usize| (2.0 * PI * fs * 0.125 * n as f64 / fs + PI / 8.0).sin();
        let mut sample_peak = 0.0f64;
        for n in 0..2048 {
            tp.observe(value(n));
        }
        tp.take();
        for n in 2048..4096 {
            sample_peak = sample_peak.max(value(n).abs());
            tp.observe(value(n));
        }
        let sp_db = crate::to_db(sample_peak);
        assert!(
            (sp_db + 0.69).abs() < 0.05,
            "sample peak {sp_db} dB, expected -0.69"
        );
        let tp_db = tp.peak_db();
        assert!(tp_db > -0.3 && tp_db < 0.1, "true peak {tp_db:.2} dB, expected ~0 dB");
    }

    #[test]
    fn true_peak_does_not_invent_peaks_across_the_band() {
        // Where the samples already land on the waveform's peaks, the meter must come back to the
        // sample peak and not read high: an over-reading meter makes the plugin believe it is at the
        // ceiling and clamp for nothing.
        let fs = 48_000.0f64;
        for &f in &[0.0f64, 20.0, 100.0, 1000.0, 4000.0, 6000.0, 12000.0, 20000.0] {
            let mut tp = TruePeakMeter::new();
            let value = |i: usize| {
                if f == 0.0 {
                    0.5
                } else {
                    0.5 * (2.0 * PI * f * i as f64 / fs).sin()
                }
            };
            for i in 0..2048 {
                tp.observe(value(i));
            }
            tp.take();
            let mut sample_peak = 0.0f64;
            for i in 2048..4096 {
                let x = value(i);
                sample_peak = sample_peak.max(x.abs());
                tp.observe(x);
            }
            let diff = tp.peak_db() - crate::to_db(sample_peak);
            assert!(diff.abs() < 0.15, "TP at {f} Hz reads {diff:+.3} dB off the sample peak");
        }
    }
}
