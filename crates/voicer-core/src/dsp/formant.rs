//! Formant (timbre) preservation for pitch shifting.
//!
//! Shifting pitch by resampling moves the whole spectrum, including the resonances of the vocal
//! tract (formants) that make a voice sound like *that person*: +5 semitones sounds like a
//! cartoon, −5 like a giant. This corrector undoes that part only.
//!
//! For every 43 ms frame (75 % overlap) it takes the spectral envelope of the original and of the
//! shifted signal (cepstral smoothing: the log spectrum keeps only its slow variations, i.e. the
//! resonances, not the individual harmonics) and multiplies the shifted spectrum by
//! `envelope(original) / envelope(shifted)`. The new harmonics stay where the shift put them;
//! their loudness again follows the original resonances. The correction is limited to ±24 dB and
//! each frame keeps the energy it had, so it never pumps.
//!
//! Streaming: the shifted signal comes in pieces; the original is random-access (same timeline).
//! Memory: a few FFT buffers (≈ 100 KB) plus at most one frame of pending input.

use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use super::hann;
use crate::audio::SAMPLE_RATE;

pub const N: usize = 2048;
pub const H: usize = N / 4;
/// Σ w² for a periodic Hann window at a hop of N/4.
const OLA_GAIN: f32 = 1.5;
const MAX_CORRECTION: f32 = 2.772_588_7; // ln(16) = 24 dB

pub struct FormantCorrector {
    lifter: usize,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    win: Vec<f32>,
    /// Shifted input from absolute index `y_base` on.
    y: Vec<f32>,
    y_base: isize,
    /// Output accumulator covering `[acc_base, acc_base + N)`.
    acc: Vec<f32>,
    acc_base: isize,
    /// Next frame to process; frame m is centred on m·H.
    m: isize,
    total: usize,
    emitted: usize,
    // scratch
    tbuf: Vec<f32>,
    xs: Vec<Complex32>,
    ys: Vec<Complex32>,
    cep: Vec<Complex32>,
    env_x: Vec<f32>,
    env_y: Vec<f32>,
    fscratch: Vec<Complex32>,
    iscratch: Vec<Complex32>,
}

impl FormantCorrector {
    /// `ratio` is the pitch ratio applied (2.0 = one octave up); `total` the signal length.
    pub fn new(ratio: f32, total: usize) -> FormantCorrector {
        let mut planner = RealFftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(N);
        let inv = planner.plan_fft_inverse(N);
        // Keep quefrencies below the shortest pitch period we expect (400 Hz, raised by the
        // shift), so harmonics never leak into the envelope.
        let sr = SAMPLE_RATE as f32;
        let lifter = ((0.8 * sr / (400.0 * ratio.max(1.0))) as usize).clamp(24, 80);
        let first = -((N / 2 / H) as isize) + 1; // earliest frame that reaches sample 0
        FormantCorrector {
            lifter,
            xs: fwd.make_output_vec(),
            ys: fwd.make_output_vec(),
            cep: fwd.make_output_vec(),
            fscratch: fwd.make_scratch_vec(),
            iscratch: inv.make_scratch_vec(),
            fwd,
            inv,
            win: hann(N),
            y: Vec::new(),
            y_base: 0,
            acc: vec![0.0; N],
            acc_base: first * H as isize - (N / 2) as isize,
            m: first,
            total,
            emitted: 0,
            tbuf: vec![0.0; N],
            env_x: vec![0.0; N / 2 + 1],
            env_y: vec![0.0; N / 2 + 1],
        }
    }

    /// Smoothed natural-log magnitude of `spec` into `env`.
    fn envelope(&mut self, which_x: bool) {
        let spec = if which_x { &self.xs } else { &self.ys };
        for (c, s) in self.cep.iter_mut().zip(spec) {
            *c = Complex32::new((s.norm() + 1e-9).ln(), 0.0);
        }
        // Real cepstrum (unnormalized inverse: divide by N later).
        let _ = self.inv.process_with_scratch(&mut self.cep, &mut self.tbuf, &mut self.iscratch);
        let l = self.lifter;
        self.tbuf[l..=N - l].fill(0.0);
        let _ = self.fwd.process_with_scratch(&mut self.tbuf, &mut self.cep, &mut self.fscratch);
        let env = if which_x { &mut self.env_x } else { &mut self.env_y };
        for (e, c) in env.iter_mut().zip(&self.cep) {
            *e = c.re / N as f32;
        }
    }

    fn frame(&mut self, x: &[f32]) {
        let start = self.m * H as isize - (N / 2) as isize;
        // Original frame.
        let n = x.len() as isize;
        for i in 0..N {
            let a = start + i as isize;
            self.tbuf[i] = if a >= 0 && a < n { x[a as usize] * self.win[i] } else { 0.0 };
        }
        let _ = self.fwd.process_with_scratch(&mut self.tbuf, &mut self.xs, &mut self.fscratch);
        // Shifted frame.
        for i in 0..N {
            let a = start + i as isize - self.y_base;
            self.tbuf[i] = if a >= 0 && (a as usize) < self.y.len() { self.y[a as usize] * self.win[i] } else { 0.0 };
        }
        let _ = self.fwd.process_with_scratch(&mut self.tbuf, &mut self.ys, &mut self.fscratch);

        let ex: f32 = self.xs.iter().map(|c| c.norm_sqr()).sum();
        let ey: f32 = self.ys.iter().map(|c| c.norm_sqr()).sum();
        if ex > 1e-9 && ey > 1e-9 {
            self.envelope(true);
            self.envelope(false);
            let mut e2 = 0.0f32;
            for k in 0..=N / 2 {
                let g = (self.env_x[k] - self.env_y[k]).clamp(-MAX_CORRECTION, MAX_CORRECTION).exp();
                self.ys[k] *= g;
                e2 += self.ys[k].norm_sqr();
            }
            let keep = (ey / e2.max(1e-12)).sqrt();
            for c in self.ys.iter_mut() {
                *c *= keep;
            }
        }
        self.ys[0].im = 0.0;
        self.ys[N / 2].im = 0.0;
        let _ = self.inv.process_with_scratch(&mut self.ys, &mut self.tbuf, &mut self.iscratch);
        let scale = 1.0 / (N as f32 * OLA_GAIN);
        for i in 0..N {
            self.acc[i] += self.tbuf[i] * self.win[i] * scale;
        }
    }

    /// Emit `[acc_base, acc_base + H)` (clipped to the signal) and advance one hop.
    fn advance(&mut self, emit: &mut impl FnMut(&[f32])) {
        let lo = self.acc_base.max(0) as usize;
        let hi = ((self.acc_base + H as isize).max(0) as usize).min(self.total);
        if hi > lo {
            let from = (lo as isize - self.acc_base) as usize;
            emit(&self.acc[from..from + hi - lo]);
            self.emitted += hi - lo;
        }
        self.acc.copy_within(H.., 0);
        self.acc[N - H..].fill(0.0);
        self.acc_base += H as isize;
        self.m += 1;
        // Drop shifted input no later frame will read.
        let keep_from = self.m * H as isize - (N / 2) as isize;
        let drop = (keep_from - self.y_base).max(0) as usize;
        if drop > 1 << 15 {
            let d = drop.min(self.y.len());
            self.y.drain(..d);
            self.y_base += d as isize;
        }
    }

    fn ready(&self, flushing: bool) -> bool {
        if self.emitted >= self.total {
            return false;
        }
        let need = self.m * H as isize + (N / 2) as isize;
        flushing || need <= self.y_base + self.y.len() as isize
    }

    /// Feed the next piece of the shifted signal; `x` is the whole original.
    pub fn push(&mut self, x: &[f32], shifted: &[f32], emit: &mut impl FnMut(&[f32])) {
        self.y.extend_from_slice(shifted);
        while self.ready(false) {
            self.frame(x);
            self.advance(emit);
        }
    }

    pub fn finish(&mut self, x: &[f32], emit: &mut impl FnMut(&[f32])) {
        while self.ready(true) {
            self.frame(x);
            self.advance(emit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::test_util::*;

    #[test]
    fn same_signal_passes_through() {
        // Original == shifted: the correction is 1 and the STFT reconstructs the input.
        let x = vowel(150.0, &[(800.0, 90.0), (1500.0, 120.0)], 0.5, 0.5);
        let mut fc = FormantCorrector::new(1.0, x.len());
        let mut y = Vec::new();
        for c in x.chunks(1000) {
            fc.push(&x, c, &mut |o| y.extend_from_slice(o));
        }
        fc.finish(&x, &mut |o| y.extend_from_slice(o));
        assert_eq!(y.len(), x.len());
        let err = x.iter().zip(&y).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(err < 1e-3, "{err}");
    }
}
