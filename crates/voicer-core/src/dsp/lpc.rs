//! Linear prediction: model a short stretch of audio as each sample predicted from the previous
//! `p`, then use the model to (a) expose what it cannot predict — clicks — and (b) fill a gap
//! with the most likely samples given the audio on both sides (least-squares AR interpolation,
//! Vaseghi & Rayner / Godsill). This is how restoration tools rebuild a click without leaving a
//! hole or a dull spot.

use std::ops::Range;

/// Add the (optionally windowed) autocorrelation of `x` at lags `0..r.len()` into `r`, so several
/// stretches (left and right of a gap) can be pooled into one model.
pub fn autocorr_add(x: &[f32], window: Option<&[f32]>, r: &mut [f64]) {
    let w: Vec<f64> = match window {
        Some(w) => x.iter().zip(w).map(|(a, b)| (*a * *b) as f64).collect(),
        None => x.iter().map(|a| *a as f64).collect(),
    };
    for (lag, rv) in r.iter_mut().enumerate() {
        if lag >= w.len() {
            break;
        }
        *rv += w[lag..].iter().zip(&w).map(|(a, b)| a * b).sum::<f64>();
    }
}

/// Levinson–Durbin. Returns the prediction-error filter `a` (`a[0] = 1`, length `r.len()`), so
/// that `e[n] = Σ a[k]·x[n−k]` is the part of `x[n]` the model cannot predict. `None` when the
/// input has no energy or the recursion turns unstable.
pub fn levinson(r: &[f64]) -> Option<Vec<f64>> {
    let p = r.len().checked_sub(1)?;
    if r[0].is_nan() || r[0] <= 1e-12 {
        return None;
    }
    // A touch of white noise (−40 dB) keeps the model well conditioned.
    let r0 = r[0] * (1.0 + 1e-4);
    let mut a = vec![0.0f64; p + 1];
    a[0] = 1.0;
    let mut err = r0;
    let mut tmp = vec![0.0f64; p + 1];
    for i in 1..=p {
        let mut acc = r[i];
        for j in 1..i {
            acc += a[j] * r[i - j];
        }
        let k = -acc / err;
        if !k.is_finite() || k.abs() >= 1.0 {
            return None;
        }
        tmp[..=i].copy_from_slice(&a[..=i]);
        for j in 1..i {
            a[j] = tmp[j] + k * tmp[i - j];
        }
        a[i] = k;
        err *= 1.0 - k * k;
        if err <= 0.0 {
            return None;
        }
    }
    Some(a)
}

/// Prediction error at `n` (needs `x[n − p ..= n]`).
#[inline]
pub fn residual_at(x: &[f32], n: usize, a: &[f64]) -> f32 {
    let mut e = 0.0f64;
    for (k, ak) in a.iter().enumerate() {
        e += ak * x[n - k] as f64;
    }
    e as f32
}

/// Replace `x[gap]` with the samples that minimise the model's prediction error across the gap.
/// Needs at least `p` known samples on each side inside `x`. Returns false (and leaves `x`
/// alone) if the system cannot be solved.
pub fn lsar_fill(x: &mut [f32], gap: Range<usize>, a: &[f64]) -> bool {
    let p = a.len() - 1;
    let m = gap.len();
    if m == 0 || gap.start < p || gap.end + p > x.len() {
        return false;
    }
    let g0 = gap.start;
    // Toeplitz band: c[d] = Σ a[k]·a[k+d].
    let c: Vec<f64> = (0..=p).map(|d| (0..=p - d).map(|k| a[k] * a[k + d]).sum()).collect();
    let mut mat = vec![0.0f64; m * m];
    for i in 0..m {
        for j in 0..m {
            let d = i.abs_diff(j);
            if d <= p {
                mat[i * m + j] = c[d];
            }
        }
    }
    // d[t] = known part of e[t], for t in [g0, g0 + m + p).
    let span = m + p;
    let mut d = vec![0.0f64; span];
    for (ti, dv) in d.iter_mut().enumerate() {
        let t = g0 + ti;
        let mut acc = 0.0;
        for (k, ak) in a.iter().enumerate() {
            let s = t - k;
            if !gap.contains(&s) {
                acc += ak * x[s] as f64;
            }
        }
        *dv = acc;
    }
    let mut b: Vec<f64> = (0..m).map(|i| -(0..=p).map(|k| a[k] * d[i + k]).sum::<f64>()).collect();
    if !cholesky_solve(&mut mat, m, &mut b) {
        return false;
    }
    if b.iter().any(|v| !v.is_finite()) {
        return false;
    }
    for (i, v) in b.iter().enumerate() {
        x[g0 + i] = *v as f32;
    }
    true
}

/// Solve `M·x = b` for symmetric positive-definite `M` (row-major `n × n`), in place: `b`
/// becomes `x`. Returns false if `M` is not positive definite.
fn cholesky_solve(mat: &mut [f64], n: usize, b: &mut [f64]) -> bool {
    for j in 0..n {
        let mut s = mat[j * n + j];
        for k in 0..j {
            s -= mat[j * n + k] * mat[j * n + k];
        }
        if s <= 0.0 {
            return false;
        }
        let l = s.sqrt();
        mat[j * n + j] = l;
        for i in j + 1..n {
            let mut s = mat[i * n + j];
            for k in 0..j {
                s -= mat[i * n + k] * mat[j * n + k];
            }
            mat[i * n + j] = s / l;
        }
    }
    for i in 0..n {
        let mut s = b[i];
        for k in 0..i {
            s -= mat[i * n + k] * b[k];
        }
        b[i] = s / mat[i * n + i];
    }
    for i in (0..n).rev() {
        let mut s = b[i];
        for k in i + 1..n {
            s -= mat[k * n + i] * b[k];
        }
        b[i] = s / mat[i * n + i];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::test_util::*;

    fn model(x: &[f32], p: usize) -> Vec<f64> {
        let mut r = vec![0.0; p + 1];
        autocorr_add(x, Some(&crate::dsp::hann(x.len())), &mut r);
        levinson(&r).unwrap()
    }

    #[test]
    fn predicts_a_sine() {
        let x = sine(500.0, 0.05, 0.5);
        let a = model(&x, 8);
        let e: f32 = (100..x.len()).map(|n| residual_at(&x, n, &a).abs()).fold(0.0, f32::max);
        assert!(e < 0.01, "{e}");
    }

    #[test]
    fn silence_has_no_model() {
        let mut r = vec![0.0; 9];
        autocorr_add(&[0.0; 256], None, &mut r);
        assert!(levinson(&r).is_none());
    }

    #[test]
    fn fills_a_gap_in_a_voice() {
        let x = vowel(140.0, &[(700.0, 90.0), (1300.0, 110.0)], 0.3, 0.5);
        let mut y = x.clone();
        let gap = 7000..7120; // 2.5 ms
        for v in &mut y[gap.clone()] {
            *v = 0.9; // a click
        }
        let mut r = vec![0.0; 33];
        let w = crate::dsp::hann(1024);
        autocorr_add(&y[gap.start - 1024..gap.start], Some(&w), &mut r);
        autocorr_add(&y[gap.end..gap.end + 1024], Some(&w), &mut r);
        let a = levinson(&r).unwrap();
        assert!(lsar_fill(&mut y, gap.clone(), &a));
        let err = rms(&x[gap.clone()].iter().zip(&y[gap.clone()]).map(|(a, b)| a - b).collect::<Vec<_>>());
        assert!(err < 0.25 * rms(&x[gap.clone()]), "err {err} vs {}", rms(&x[gap.clone()]));
        assert_eq!(&x[..gap.start], &y[..gap.start]);
        assert_eq!(&x[gap.end..], &y[gap.end..]);
    }
}
