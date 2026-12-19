//! Pitch shifting and speed changes, built from [`stretch`](super::stretch) (WSOLA),
//! [`sinc`](super::sinc) (resampling) and [`formant`](super::formant) (timbre).
//!
//! - **Pitch** by `s` semitones (ratio `r = 2^(s/12)`): stretch to `r×` the length keeping the
//!   pitch, then read that back `r×` faster. Length is unchanged; pitch moves by `r`. With
//!   `preserve_timbre`, the formants are put back where they were, so the voice gets deeper or
//!   higher without turning into a giant or a cartoon. Up to about ±4 semitones this sounds
//!   natural on speech; further out it is an effect.
//! - **Speed** by a factor `f`: WSOLA alone (pitch kept), or plain resampling (pitch follows, like
//!   a tape played faster).
//!
//! The stages are chained in streaming fashion, so the intermediate stretched signal is never
//! held in full: memory is the output plus each stage's small scratch.

use super::formant::FormantCorrector;
use super::sinc::{Resampler, resample_to};
use super::stretch::{self, stretch};
use super::{Cancelled, Progress};

pub const MAX_SEMITONES: f32 = 12.0;
pub const MIN_SPEED: f64 = 0.5;
pub const MAX_SPEED: f64 = 2.0;

pub fn ratio(semitones: f32) -> f64 {
    2f64.powf(semitones as f64 / 12.0)
}

/// Shift `x` by `semitones` (clamped to ±12), same length.
pub fn shift(x: &[f32], semitones: f32, preserve_timbre: bool, progress: &Progress) -> Result<Vec<f32>, Cancelled> {
    let st = semitones.clamp(-MAX_SEMITONES, MAX_SEMITONES);
    let n = x.len();
    if st.abs() < 1e-3 || n == 0 {
        return Ok(x.to_vec());
    }
    let r = ratio(st);
    let speed = 1.0 / r;
    let mid = stretch::out_len(n, speed);
    let mut out: Vec<f32> = Vec::with_capacity(n);
    let mut rs = Resampler::new(mid as f64 / n as f64, n);
    let mut fc = preserve_timbre.then(|| FormantCorrector::new(r as f32, n));
    {
        let mut sink = |c: &[f32]| match fc.as_mut() {
            Some(f) => f.push(x, c, &mut |o| out.extend_from_slice(o)),
            None => out.extend_from_slice(c),
        };
        stretch(x, speed, progress, 0.0, 0.97, &mut |c| rs.push(c, &mut sink))?;
        rs.finish(&mut sink);
    }
    if let Some(f) = fc.as_mut() {
        f.finish(x, &mut |o| out.extend_from_slice(o));
    }
    out.resize(n, 0.0);
    progress.step(1.0)?;
    Ok(out)
}

/// Play `x` `speed` times faster (clamped to 0.5–2). `keep_pitch` uses WSOLA; otherwise the pitch
/// moves with the speed.
pub fn change_speed(x: &[f32], speed: f64, keep_pitch: bool, progress: &Progress) -> Result<Vec<f32>, Cancelled> {
    let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
    let total = stretch::out_len(x.len(), speed);
    let out = if keep_pitch {
        stretch::stretch_vec(x, speed, progress)?
    } else {
        progress.step(0.1)?;
        resample_to(x, total)
    };
    progress.step(1.0)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::test_util::*;
    use realfft::RealFftPlanner;

    #[test]
    fn octave_up_doubles_frequency_same_length() {
        let x = sine(220.0, 1.5, 0.5);
        for preserve in [false, true] {
            let y = shift(&x, 12.0, preserve, &Progress::default()).unwrap();
            assert_eq!(y.len(), x.len());
            let mid = &y[y.len() / 4..y.len() * 3 / 4];
            let f = zc_freq(mid);
            assert!((f / 440.0 - 1.0).abs() < 0.01, "preserve={preserve}: {f}");
            let lr = rms(mid) / rms(&x);
            assert!((0.75..1.25).contains(&lr), "preserve={preserve}: level {lr}");
        }
    }

    #[test]
    fn down_three_semitones() {
        let x = sine(300.0, 1.0, 0.5);
        let y = shift(&x, -3.0, false, &Progress::default()).unwrap();
        let want = 300.0 / 2f32.powf(0.25);
        let f = zc_freq(&y[y.len() / 4..y.len() * 3 / 4]);
        assert!((f / want - 1.0).abs() < 0.01, "{f} vs {want}");
    }

    /// Spectral centroid between 300 Hz and 4 kHz of the middle half: tracks the formants.
    fn centroid(x: &[f32]) -> f32 {
        let n = 4096;
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n);
        let w = crate::dsp::hann(n);
        let mut acc = vec![0.0f32; n / 2 + 1];
        let mid = &x[x.len() / 4..x.len() * 3 / 4];
        for c in mid.chunks_exact(n) {
            let mut buf: Vec<f32> = c.iter().zip(&w).map(|(a, b)| a * b).collect();
            let mut spec = fft.make_output_vec();
            fft.process(&mut buf, &mut spec).unwrap();
            for (a, s) in acc.iter_mut().zip(&spec) {
                *a += s.norm_sqr();
            }
        }
        let bin = SR / n as f32;
        let (lo, hi) = ((300.0 / bin) as usize, (4000.0 / bin) as usize);
        let num: f32 = (lo..hi).map(|k| k as f32 * bin * acc[k]).sum();
        let den: f32 = acc[lo..hi].iter().sum();
        num / den
    }

    #[test]
    fn timbre_is_kept_only_when_asked() {
        let x = vowel(120.0, &[(800.0, 100.0), (1400.0, 120.0)], 2.0, 0.5);
        let c0 = centroid(&x);
        let plain = shift(&x, 5.0, false, &Progress::default()).unwrap();
        let kept = shift(&x, 5.0, true, &Progress::default()).unwrap();
        let (cp, ck) = (centroid(&plain), centroid(&kept));
        // plain shifting drags the formants up with the pitch (×1.33)…
        assert!(cp / c0 > 1.2, "plain {cp} vs {c0}");
        // …preserving timbre keeps them where they were.
        assert!((ck / c0 - 1.0).abs() < 0.08, "kept {ck} vs {c0}");
    }

    #[test]
    fn speed_lengths_and_pitch() {
        let x = sine(250.0, 1.0, 0.5);
        let fast = change_speed(&x, 1.5, true, &Progress::default()).unwrap();
        assert_eq!(fast.len(), stretch::out_len(x.len(), 1.5));
        assert!((zc_freq(&fast[4000..fast.len() - 4000]) / 250.0 - 1.0).abs() < 0.01);
        let tape = change_speed(&x, 1.5, false, &Progress::default()).unwrap();
        assert_eq!(tape.len(), fast.len());
        assert!((zc_freq(&tape[4000..tape.len() - 4000]) / 375.0 - 1.0).abs() < 0.01);
    }
}
