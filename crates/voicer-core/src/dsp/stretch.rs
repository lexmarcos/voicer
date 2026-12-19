//! Time stretching without changing pitch: WSOLA (waveform-similarity overlap-add).
//!
//! The output is built from 32 ms Hann-windowed grains laid down every 16 ms. Each grain is read
//! from the input near where the speed says it should be, shifted by up to ±10 ms to the spot
//! whose waveform best continues the previous grain. Because grains are aligned on the waveform
//! itself (not on a spectrum), voices keep their pitch period intact and avoid the "phasey" sound
//! of frequency-domain stretchers; this is the classic choice for speech.
//!
//! The search runs on a 4× decimated copy of the local span (coarse) and is then refined at full
//! rate, so its cost stays around 7 M multiply-adds per second of output.
//!
//! Streaming: output is handed to `emit` as soon as it is final. Memory is a few grains of
//! scratch (≈ 30 KB) whatever the input length; the caller owns the output.

use super::{Cancelled, Progress, hann};

/// Grain length (32 ms).
pub const WIN: usize = 1536;
/// Output hop (16 ms): Hann grains at half overlap sum to exactly 1.
pub const HOP: usize = WIN / 2;
/// Alignment search range either side of the nominal position (±10 ms: covers a full pitch
/// period down to 50 Hz).
pub const TOL: usize = 480;
const DEC: usize = 4;

/// Output length for a given speed (2.0 = twice as fast, half as long).
pub fn out_len(n: usize, speed: f64) -> usize {
    (n as f64 / speed).round() as usize
}

/// Copy `x[start..start+out.len()]` into `out`, with zeros outside `x`.
fn read(x: &[f32], start: isize, out: &mut [f32]) {
    let n = x.len() as isize;
    let a = start.clamp(0, n);
    let b = (start + out.len() as isize).clamp(0, n);
    out.fill(0.0);
    if b > a {
        let o = (a - start) as usize;
        out[o..o + (b - a) as usize].copy_from_slice(&x[a as usize..b as usize]);
    }
}

fn decimate(x: &[f32], out: &mut [f32]) {
    for (o, c) in out.iter_mut().zip(x.as_chunks::<DEC>().0) {
        *o = c.iter().sum::<f32>();
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

struct Search {
    nat: Vec<f32>,
    span: Vec<f32>,
    natd: Vec<f32>,
    spand: Vec<f32>,
}

impl Search {
    fn new() -> Search {
        Search {
            nat: vec![0.0; WIN],
            span: vec![0.0; WIN + 2 * TOL],
            natd: vec![0.0; WIN / DEC],
            spand: vec![0.0; (WIN + 2 * TOL) / DEC],
        }
    }

    /// Input start in `[nominal − TOL, nominal + TOL]` whose grain best continues `natural`.
    fn best(&mut self, x: &[f32], nominal: isize, natural: isize) -> isize {
        read(x, natural, &mut self.nat);
        let e_nat = dot(&self.nat, &self.nat);
        if e_nat < 1e-10 {
            return nominal; // silence: nothing to align
        }
        read(x, nominal - TOL as isize, &mut self.span);
        decimate(&self.nat, &mut self.natd);
        decimate(&self.span, &mut self.spand);

        // Coarse: normalized cross-correlation on the decimated signals.
        let l = self.natd.len();
        let lags = (2 * TOL) / DEC + 1;
        let mut e: f32 = self.spand[..l].iter().map(|v| v * v).sum();
        let (mut best, mut best_score) = (0usize, f32::MIN);
        for d in 0..lags {
            if d > 0 {
                e += self.spand[d + l - 1].powi(2) - self.spand[d - 1].powi(2);
            }
            let s = dot(&self.natd, &self.spand[d..d + l]) / (e.max(0.0) + 1e-9).sqrt();
            if s > best_score {
                best_score = s;
                best = d;
            }
        }
        // Fine: full rate around the coarse winner.
        let lo = (best * DEC).saturating_sub(DEC);
        let hi = (best * DEC + DEC).min(2 * TOL);
        let (mut fine, mut fine_score) = (best * DEC, f32::MIN);
        for o in lo..=hi {
            let seg = &self.span[o..o + WIN];
            let s = dot(&self.nat, seg) / (dot(seg, seg) + 1e-9).sqrt();
            if s > fine_score {
                fine_score = s;
                fine = o;
            }
        }
        nominal - TOL as isize + fine as isize
    }
}

/// Stretch `x` so it plays `speed` times faster with the same pitch. Exactly
/// [`out_len`]`(x.len(), speed)` samples are passed to `emit`, in order. Progress goes from `p0`
/// to `p1`.
pub fn stretch(
    x: &[f32],
    speed: f64,
    progress: &Progress,
    p0: f64,
    p1: f64,
    emit: &mut impl FnMut(&[f32]),
) -> Result<(), Cancelled> {
    let total = out_len(x.len(), speed);
    if (speed - 1.0).abs() < 1e-9 {
        emit(x);
        return Ok(());
    }
    if total == 0 {
        return Ok(());
    }
    let win = hann(WIN);
    let ha = HOP as f64 * speed;
    let half = (WIN / 2) as isize;
    let mut acc = vec![0.0f32; WIN];
    let mut grain = vec![0.0f32; WIN];
    let mut search = Search::new();
    let mut emitted = 0usize;
    let mut prev = -half;
    let mut k = 0usize;
    loop {
        // Grain k covers output [k·HOP − WIN/2, k·HOP + WIN/2).
        let os = (k * HOP) as isize - half;
        let is = if k == 0 {
            -half
        } else {
            let nominal = (k as f64 * ha).round() as isize - half;
            search.best(x, nominal, prev + HOP as isize)
        };
        read(x, is, &mut grain);
        for ((a, g), w) in acc.iter_mut().zip(&grain).zip(&win) {
            *a += g * w;
        }
        // Output [os, os + HOP) is now final.
        let lo = os.max(0) as usize;
        let hi = ((os + HOP as isize).max(0) as usize).min(total);
        if hi > lo {
            let from = (lo as isize - os) as usize;
            emit(&acc[from..from + (hi - lo)]);
            emitted += hi - lo;
        }
        acc.copy_within(HOP.., 0);
        acc[WIN - HOP..].fill(0.0);
        prev = is;
        k += 1;
        if emitted >= total {
            break;
        }
        if k.is_multiple_of(256) {
            progress.step(p0 + (p1 - p0) * emitted as f64 / total as f64)?;
        }
    }
    Ok(())
}

/// Convenience: stretch into a new Vec.
pub fn stretch_vec(x: &[f32], speed: f64, progress: &Progress) -> Result<Vec<f32>, Cancelled> {
    let mut out = Vec::with_capacity(out_len(x.len(), speed));
    stretch(x, speed, progress, 0.0, 1.0, &mut |c| out.extend_from_slice(c))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::analysis::FRAME;
    use crate::dsp::test_util::*;

    #[test]
    fn length_is_exact() {
        let x = sine(200.0, 1.0, 0.5);
        for speed in [0.5, 0.73, 1.0, 1.25, 1.5, 2.0] {
            let y = stretch_vec(&x, speed, &Progress::default()).unwrap();
            assert_eq!(y.len(), out_len(x.len(), speed), "speed {speed}");
        }
        assert!(stretch_vec(&[], 1.5, &Progress::default()).unwrap().is_empty());
    }

    #[test]
    fn keeps_pitch_and_level() {
        for f in [110.0, 220.0, 330.0] {
            let x = sine(f, 2.0, 0.5);
            for speed in [0.6, 0.8, 1.3, 1.8] {
                let y = stretch_vec(&x, speed, &Progress::default()).unwrap();
                let mid = &y[y.len() / 4..y.len() * 3 / 4];
                let g = zc_freq(mid);
                assert!((g / f - 1.0).abs() < 0.01, "{f} Hz at {speed}×: got {g}");
                // well-aligned grains never cancel: every 10 ms frame keeps the level
                for c in mid.chunks(FRAME) {
                    let r = rms(c) / rms(&x);
                    assert!((0.9..1.1).contains(&r), "{f} Hz at {speed}×: frame level {r}");
                }
            }
        }
    }

    #[test]
    fn voice_stays_continuous() {
        let x = vowel(130.0, &[(700.0, 90.0), (1200.0, 110.0)], 1.5, 0.5);
        let y = stretch_vec(&x, 1.4, &Progress::default()).unwrap();
        // 30 ms frames span several pitch periods, so their level is steady in the original;
        // a badly aligned grain would show up as a dip (cancellation) or a bump.
        let r0 = rms(&x[4800..x.len() - 4800]);
        for c in x[4800..x.len() - 4800].as_chunks::<{ 3 * FRAME }>().0 {
            assert!((0.85..1.15).contains(&(rms(c) / r0)), "original itself unsteady");
        }
        for c in y[4800..y.len() - 4800].as_chunks::<{ 3 * FRAME }>().0 {
            let r = rms(c) / r0;
            assert!((0.8..1.2).contains(&r), "level {r}");
        }
    }

    #[test]
    fn cancels() {
        let x = sine(200.0, 30.0, 0.5);
        let p = Progress::default();
        p.cancel();
        assert_eq!(stretch_vec(&x, 1.5, &p).unwrap_err(), Cancelled);
    }
}
