//! Mouth-noise removal for narration: the little clicks of a dry mouth, tongue and saliva, and the
//! lip smacks just before or after speaking.
//!
//! Two passes, both length-preserving:
//!
//! **Clicks** (≲ 3 ms). A 24th-order linear predictor is fitted to every 21 ms of audio; its
//! residual is what the model could not predict. Speech and room tone leave a small, steady
//! residual; a click leaves a spike. A spike becomes a repair only if
//! - it is `k` times above the local residual level (robust: from the median), and
//! - it is short (longer bursts are consonants such as “t” or “k”, which are left alone), and
//! - it *stands out* from everything within ±15 ms by a margin. Voiced speech leaves a spike at
//!   every glottal pulse, all of similar size; a click is the odd one out. This is what keeps the
//!   tool from chewing on vowels.
//!
//! Each accepted click is rebuilt by least-squares AR interpolation from ±21 ms of context
//! ([`lpc::lsar_fill`]): the waveform continues through the gap as if the click never happened.
//! Samples outside the repaired spans are left bit-identical.
//!
//! **Lip noises** (≲ 60 ms). Short sounds that sit alone in a pause — at least 150 ms of silence
//! before and 60 ms after — and that are clicky (high crest factor) or mostly high-frequency
//! are faded down to the room-tone level, with 5 ms fades, so the pause stays natural.
//!
//! Detection runs on parallel threads, each over its own stretch of the take. Memory: the output
//! copy plus ≈ 60 KB of scratch per thread and one `Range` per repair.

use std::ops::Range;

use super::analysis::{self, FRAME, Levels, Profile};
use super::lpc::{autocorr_add, levinson, lsar_fill, residual_at};
use super::{Biquad, Cancelled, Progress, hann, to_db};

const BLOCK: usize = 1024;
const ORDER: usize = 24;
/// Residual kept either side of a block for the "stands out" test (±16 ms).
const MARGIN: usize = 768;
const NEIGHBOUR: usize = 720;
/// Over-threshold samples closer than this belong to the same click.
const MERGE: usize = 24;
/// Repair span around the detected samples: the onset is sharp, the ringing trails.
const PRE: usize = 16;
const POST: usize = 48;
const MAX_GAP: usize = 256;
const CONTEXT: usize = 1024;
const FILL_ORDER: usize = 32;
const FADE: usize = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Strength {
    Light,
    #[default]
    Medium,
    Strong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct DeclickParams {
    pub strength: Strength,
    /// Also fade down isolated lip noises in pauses.
    pub lip_noises: bool,
}

struct Tuning {
    k: f32,
    stand_out: f32,
    max_event: usize,
    max_lip_frames: usize,
    /// What a repair removes must be at least this "high" (energy above 3 kHz relative to all
    /// of it, dB). Mouth clicks are bright and broadband; a repair that would mostly remove low
    /// frequencies is touching a voice onset or a plosive instead, and is undone.
    min_bright_db: f32,
}

impl Strength {
    fn tuning(self) -> Tuning {
        match self {
            Strength::Light => {
                Tuning { k: 12.0, stand_out: 3.0, max_event: 48, max_lip_frames: 4, min_bright_db: -6.0 }
            }
            Strength::Medium => {
                Tuning { k: 9.0, stand_out: 2.2, max_event: 96, max_lip_frames: 6, min_bright_db: -9.0 }
            }
            Strength::Strong => {
                Tuning { k: 6.5, stand_out: 1.7, max_event: 144, max_lip_frames: 8, min_bright_db: -12.0 }
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeclickReport {
    /// Rebuilt spans, relative to the input. Sorted, disjoint.
    pub clicks: Vec<Range<usize>>,
    /// Faded-down lip noises, relative to the input. Sorted, disjoint.
    pub lip_noises: Vec<Range<usize>>,
}

/// Find the clicks in `x[from..to)` (the residual looks a little outside that range).
fn detect(x: &[f32], from: usize, to: usize, t: &Tuning, progress: &Progress) -> Result<Vec<Range<usize>>, Cancelled> {
    let n = x.len();
    let win = hann(2 * BLOCK);
    let mut gaps: Vec<Range<usize>> = Vec::new();
    let mut res: Vec<f32> = Vec::with_capacity(BLOCK + 2 * MARGIN);
    let mut mags: Vec<f32> = Vec::with_capacity(BLOCK + 2 * MARGIN);
    let mut r = vec![0.0f64; ORDER + 1];
    let mut done_until = from; // detected events never restart inside an earlier one
    let mut s = from;
    let mut blocks = 0usize;
    while s < to {
        let e = (s + BLOCK).min(to);
        blocks += 1;
        if blocks.is_multiple_of(64) && progress.is_cancelled() {
            return Err(Cancelled);
        }
        // Model from the 43 ms around the block.
        let (ws, we) = ((s + BLOCK / 2).saturating_sub(BLOCK), (s + BLOCK / 2 + BLOCK).min(n));
        if we - ws < 4 * ORDER {
            s = e;
            continue;
        }
        r.fill(0.0);
        autocorr_add(&x[ws..we], Some(&win[..we - ws]), &mut r);
        let Some(a) = levinson(&r) else {
            s = e;
            continue;
        };
        // Residual over the block plus margins.
        let rs = s.saturating_sub(MARGIN).max(ORDER);
        let re = (e + MARGIN).min(n);
        if re <= rs {
            s = e;
            continue;
        }
        res.clear();
        res.extend((rs..re).map(|i| residual_at(x, i, &a)));
        mags.clear();
        mags.extend(res.iter().map(|v| v.abs()));
        let mid = mags.len() / 2;
        let med = *mags.select_nth_unstable_by(mid, |p, q| p.total_cmp(q)).1;
        let sigma = (1.4826 * med).max(1e-5);
        let thr = t.k * sigma;

        let at = |i: usize| res[i - rs].abs();
        let mut i = s.max(rs).max(done_until);
        while i < e {
            if at(i) <= thr {
                i += 1;
                continue;
            }
            // Grow the event while over-threshold samples keep coming within MERGE.
            let a0 = i;
            let mut b0 = i;
            let mut j = i + 1;
            while j < re && j <= b0 + MERGE {
                if at(j) > thr {
                    b0 = j;
                }
                j += 1;
            }
            done_until = b0 + 1;
            i = b0 + 1;
            let len = b0 - a0 + 1;
            if len > t.max_event {
                continue; // a burst, not a click
            }
            let peak = (a0..=b0).map(at).fold(0.0f32, f32::max);
            // The loudest residual nearby, outside the event itself.
            let (q0, q1) = (a0.saturating_sub(NEIGHBOUR).max(rs), (b0 + NEIGHBOUR + 1).min(re));
            let (x0, x1) = (a0.saturating_sub(MERGE + 8), b0 + MERGE + 8);
            let rival = (q0..q1).filter(|q| *q < x0 || *q > x1).map(at).fold(0.0f32, f32::max);
            if peak < t.stand_out * rival {
                continue; // one of many similar spikes: glottal pulses, not a click
            }
            let g0 = a0.saturating_sub(PRE);
            let g1 = (b0 + 1 + POST).min(n);
            let g1 = g1.min(g0 + MAX_GAP);
            match gaps.last_mut() {
                Some(last) if g0 <= last.end => last.end = last.end.max(g1),
                _ => gaps.push(g0..g1),
            }
        }
        s = e;
    }
    Ok(gaps)
}

/// Pitch period around `gap`, if the audio there is clearly periodic (voiced speech):
/// `(period, correlation)`, from the 10 ms either side of the gap.
fn period_near(y: &[f32], gap: &Range<usize>) -> Option<(usize, f32)> {
    const L: usize = 480;
    const T_MIN: usize = 64; // 750 Hz
    const T_MAX: usize = 720; // 67 Hz
    let corr = |a: &[f32], b: &[f32]| {
        let (mut ab, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
        for (x, z) in a.iter().zip(b) {
            ab += (*x * *z) as f64;
            aa += (*x * *x) as f64;
            bb += (*z * *z) as f64;
        }
        (ab / (aa * bb).sqrt().max(1e-12)) as f32
    };
    let left_ok = gap.start >= L + T_MAX;
    let right_ok = gap.end + L + T_MAX <= y.len();
    if !left_ok && !right_ok {
        return None;
    }
    let mut best: Option<(usize, f32)> = None;
    for t in T_MIN..=T_MAX {
        let (mut sum, mut k) = (0.0f32, 0.0f32);
        if left_ok {
            let a = &y[gap.start - L..gap.start];
            sum += corr(a, &y[gap.start - L - t..gap.start - t]);
            k += 1.0;
        }
        if right_ok {
            let a = &y[gap.end..gap.end + L];
            sum += corr(a, &y[gap.end + t..gap.end + L + t]);
            k += 1.0;
        }
        let c = sum / k;
        if best.is_none_or(|(_, b)| c > b) {
            best = Some((t, c));
        }
    }
    best
}

fn ar_model(left: &[f32], right: &[f32]) -> Option<Vec<f64>> {
    let mut r = vec![0.0f64; FILL_ORDER + 1];
    autocorr_add(left, Some(&hann(left.len())), &mut r);
    autocorr_add(right, Some(&hann(right.len())), &mut r);
    levinson(&r)
}

/// Rebuild `y[gap]` from its surroundings.
///
/// In voiced speech a glottal pulse may fall inside the gap, and a pure AR model cannot invent
/// it. There, the gap is first filled with the average of the waveform one pitch period before
/// and after (which carries the pulse), and the AR interpolation only rebuilds the small
/// difference between that template and the real signal, so the joins stay seamless.
///
/// Falls back to a straight line if the context is too short or the solution is implausible.
fn repair(y: &mut [f32], gap: Range<usize>) {
    let n = y.len();
    let l0 = gap.start.saturating_sub(CONTEXT);
    let r1 = (gap.end + CONTEXT).min(n);
    let (left, right) = (gap.start - l0, r1 - gap.end);
    let ctx_peak = y[l0..gap.start].iter().chain(&y[gap.end..r1]).fold(0.0f32, |m, v| m.max(v.abs()));
    let mut filled: Option<Vec<f32>> = None;
    if left > 2 * FILL_ORDER && right > 2 * FILL_ORDER {
        // Voiced: template + AR on the difference.
        if let Some((t, c)) = period_near(y, &gap)
            && c > 0.6
            && gap.len() < t
            && l0 >= t
            && r1 + t <= n
        {
            let tmpl: Vec<f32> = (l0..r1)
                .map(|i| {
                    let (a, b) = (i - t, i + t);
                    match (gap.contains(&a), gap.contains(&b)) {
                        (false, false) => 0.5 * (y[a] + y[b]),
                        (true, false) => y[b],
                        _ => y[a],
                    }
                })
                .collect();
            let mut d: Vec<f32> = (l0..r1).map(|i| y[i] - tmpl[i - l0]).collect();
            let g = gap.start - l0..gap.end - l0;
            if let Some(a) = ar_model(&d[..g.start], &d[g.end..])
                && lsar_fill(&mut d, g.clone(), &a)
            {
                filled = Some(g.clone().map(|i| tmpl[i] + d[i]).collect());
            }
        }
        // Unvoiced or silence: plain AR interpolation.
        if filled.is_none()
            && let Some(a) = ar_model(&y[l0..gap.start], &y[gap.end..r1])
        {
            let mut w = y[l0..r1].to_vec();
            if lsar_fill(&mut w, gap.start - l0..gap.end - l0, &a) {
                filled = Some(w[gap.start - l0..gap.end - l0].to_vec());
            }
        }
    }
    match filled {
        // Plausibility: the rebuilt samples should not exceed the context's own peak.
        Some(f) if f.iter().fold(0.0f32, |m, v| m.max(v.abs())) <= 1.5 * ctx_peak + 1e-4 => {
            y[gap].copy_from_slice(&f);
        }
        _ => {
            let a = if gap.start > 0 { y[gap.start - 1] } else { 0.0 };
            let b = if gap.end < n { y[gap.end] } else { 0.0 };
            let m = gap.len() as f32 + 1.0;
            for (i, v) in y[gap].iter_mut().enumerate() {
                *v = a + (b - a) * (i as f32 + 1.0) / m;
            }
        }
    }
}

/// How bright the removed part of a repair is: energy above 3 kHz relative to all of it (dB).
fn brightness_db(removed: &[f32]) -> f32 {
    let sr = crate::audio::SAMPLE_RATE as f64;
    let mut h1 = Biquad::highpass(sr, 3000.0, std::f64::consts::FRAC_1_SQRT_2);
    let mut h2 = Biquad::highpass(sr, 3000.0, std::f64::consts::FRAC_1_SQRT_2);
    let (mut all, mut high) = (0.0f64, 0.0f64);
    for &v in removed {
        let h = h2.run(h1.run(v)) as f64;
        all += (v as f64).powi(2);
        high += h * h;
    }
    to_db(high / all.max(1e-20))
}

/// Short, isolated, clicky or hissy sounds in pauses, as sample ranges.
fn find_lip_noises(
    x: &[f32],
    levels: &Levels,
    profile: &Profile,
    t: &Tuning,
    (at_start, at_end): (bool, bool),
) -> Vec<Range<usize>> {
    if !profile.separable() {
        return Vec::new();
    }
    let active = analysis::activity(levels, profile);
    let runs = analysis::runs(&active);
    let mut out = Vec::new();
    for (idx, &(fs, fe, speech)) in runs.iter().enumerate() {
        if !speech || fe - fs > t.max_lip_frames {
            continue;
        }
        let before = if idx > 0 { runs[idx - 1].1 - runs[idx - 1].0 } else { 0 };
        let after = runs.get(idx + 1).map(|r| r.1 - r.0).unwrap_or(0);
        // A sound cut off by the edge of a selection may be the end of a word: the edge only
        // counts as silence when it is the edge of the take.
        let first_ok = if idx == 0 { at_start } else { before >= 15 };
        let last_ok = if idx + 1 == runs.len() { at_end } else { after >= 6 };
        let isolated = first_ok && last_ok && runs.len() > 1;
        if !isolated {
            continue;
        }
        let (s, e) = (fs * FRAME, (fe * FRAME).min(x.len()));
        let seg = &x[s..e];
        let peak = seg.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let rms = (seg.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / seg.len().max(1) as f64).sqrt() as f32;
        let crest = peak / rms.max(1e-9);
        let pow = |db: &[f32]| db.iter().map(|d| 10f64.powf(*d as f64 / 10.0)).sum::<f64>();
        let hf_rel = 10.0 * (pow(&levels.high[fs..fe]) / pow(&levels.full[fs..fe]).max(1e-20)).log10();
        if crest >= 5.0 || hf_rel >= -12.0 {
            out.push(s..e);
        }
    }
    out
}

fn fade_down(y: &mut [f32], span: Range<usize>, target_rms: f32) {
    let n = y.len();
    let s = span.start.saturating_sub(FADE);
    let e = (span.end + 2 * FADE).min(n);
    let seg = &y[span.clone()];
    let rms = (seg.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / seg.len().max(1) as f64).sqrt() as f32;
    let g = (target_rms / rms.max(1e-9)).clamp(0.0, 1.0);
    let ramp = |t: f32| 0.5 - 0.5 * (std::f32::consts::PI * t.clamp(0.0, 1.0)).cos(); // 0→1
    for (i, v) in y[s..e].iter_mut().enumerate() {
        let p = s + i;
        let into = if p < span.start { ramp((p + FADE - span.start) as f32 / FADE as f32) } else { 1.0 };
        let out = if p >= span.end + FADE { 1.0 - ramp((p - span.end - FADE) as f32 / FADE as f32) } else { 1.0 };
        let depth = into.min(out); // 0 = untouched, 1 = fully at gain g
        *v *= 1.0 - depth * (1.0 - g);
    }
}

/// Remove mouth clicks (and, optionally, lip noises in pauses) from `x`. `edges` says whether `x`
/// starts / ends at the take boundary.
pub fn declick(
    x: &[f32],
    params: DeclickParams,
    edges: (bool, bool),
    progress: &Progress,
) -> Result<(Vec<f32>, DeclickReport), Cancelled> {
    let t = params.strength.tuning();
    let n = x.len();
    let threads = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(4).clamp(1, 16);
    let per = n.div_ceil(threads).max(BLOCK * 8);
    let parts: Vec<Range<usize>> = (0..n).step_by(per.max(1)).map(|s| s..(s + per).min(n)).collect();
    let results: Vec<Result<Vec<Range<usize>>, Cancelled>> = std::thread::scope(|sc| {
        let hs: Vec<_> = parts.iter().map(|p| sc.spawn(|| detect(x, p.start, p.end, &t, progress))).collect();
        hs.into_iter().map(|h| h.join().unwrap_or(Err(Cancelled))).collect()
    });
    progress.step(0.6)?;
    let mut clicks: Vec<Range<usize>> = Vec::new();
    for r in results {
        for g in r? {
            match clicks.last_mut() {
                Some(last) if g.start <= last.end => last.end = last.end.max(g.end),
                _ => clicks.push(g),
            }
        }
    }
    let mut y = x.to_vec();
    let mut removed = Vec::with_capacity(MAX_GAP);
    let total = clicks.len();
    clicks.retain(|g| {
        repair(&mut y, g.clone());
        removed.clear();
        removed.extend(x[g.clone()].iter().zip(&y[g.clone()]).map(|(a, b)| a - b));
        let keep = brightness_db(&removed) >= t.min_bright_db;
        if !keep {
            y[g.clone()].copy_from_slice(&x[g.clone()]);
        }
        keep
    });
    progress.step(0.6 + 0.2 * (total > 0) as u8 as f64)?;
    let mut lips = Vec::new();
    if params.lip_noises {
        let levels = analysis::levels(&y, progress, 0.8, 0.95)?;
        let profile = Profile::of(&levels);
        lips = find_lip_noises(&y, &levels, &profile, &t, edges);
        let floor_rms = 10f32.powf(profile.floor_db / 20.0);
        for s in &lips {
            fade_down(&mut y, s.clone(), floor_rms);
        }
    }
    progress.step(1.0)?;
    Ok((y, DeclickReport { clicks, lip_noises: lips }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::Biquad;
    use crate::dsp::test_util::*;

    fn params(s: Strength) -> DeclickParams {
        DeclickParams { strength: s, lip_noises: false }
    }

    /// A click: a 1 ms decaying high-frequency burst.
    fn add_click(x: &mut [f32], at: usize, amp: f32) {
        for i in 0..48 {
            let env = (-(i as f32) / 10.0).exp();
            x[at + i] += amp * env * if i % 2 == 0 { 1.0 } else { -1.0 } * (1.0 - i as f32 / 60.0);
        }
    }

    fn speechlike() -> Vec<f32> {
        let mut rng = Lcg(21);
        let mut x: Vec<f32> = (0..24_000).map(|_| rng.next() * 0.002).collect();
        x.extend(vowel(130.0, &[(700.0, 90.0), (1200.0, 110.0)], 0.8, 0.5));
        x.extend((0..24_000).map(|_| rng.next() * 0.002));
        x.extend(vowel(190.0, &[(400.0, 90.0), (2200.0, 110.0)], 0.6, 0.5));
        x.extend((0..24_000).map(|_| rng.next() * 0.002));
        x
    }

    #[test]
    fn leaves_clean_voice_alone() {
        let x = speechlike();
        for s in [Strength::Light, Strength::Medium, Strength::Strong] {
            let (y, rep) = declick(&x, params(s), (true, true), &Progress::default()).unwrap();
            assert!(rep.clicks.is_empty(), "{s:?}: false clicks {:?}", rep.clicks);
            assert_eq!(y, x);
        }
    }

    #[test]
    fn removes_clicks_in_pauses_and_in_speech() {
        let clean = speechlike();
        let mut x = clean.clone();
        let spots = [10_000, 30_000, 45_000, 70_000, 110_000];
        for &at in &spots {
            add_click(&mut x, at, 0.3);
        }
        let (y, rep) = declick(&x, params(Strength::Medium), (true, true), &Progress::default()).unwrap();
        for &at in &spots {
            assert!(
                rep.clicks.iter().any(|g| g.start <= at && g.end >= at + 20),
                "missed click at {at}: {:?}",
                rep.clicks
            );
        }
        assert!(rep.clicks.len() <= spots.len(), "{:?}", rep.clicks);
        // samples outside the repairs are bit-identical
        let mut pos = 0;
        for g in &rep.clicks {
            assert_eq!(&y[pos..g.start], &x[pos..g.start]);
            pos = g.end;
        }
        assert_eq!(&y[pos..], &x[pos..]);
        // and the repaired audio is close to the clean original
        for g in &rep.clicks {
            let err: Vec<f32> = y[g.clone()].iter().zip(&clean[g.clone()]).map(|(a, b)| a - b).collect();
            let orig: Vec<f32> = x[g.clone()].iter().zip(&clean[g.clone()]).map(|(a, b)| a - b).collect();
            assert!(rms(&err) < 0.3 * rms(&orig), "repair at {g:?} did not remove the click");
        }
    }

    #[test]
    fn plosive_burst_before_voicing_is_untouched() {
        // closure silence, a 10 ms noisy burst (a "t"), 20 ms aspiration gap, then a vowel
        let mut rng = Lcg(9);
        let mut x: Vec<f32> = (0..24_000).map(|_| rng.next() * 0.002).collect();
        let (mut h1, mut h2) = (Biquad::highpass(48_000.0, 2500.0, 0.7), Biquad::highpass(48_000.0, 2500.0, 0.7));
        x.extend((0..480).map(|i| h2.run(h1.run(rng.next() * 0.4)) * (1.0 - i as f32 / 480.0)));
        x.extend((0..960).map(|_| rng.next() * 0.01));
        x.extend(vowel(140.0, &[(700.0, 90.0), (1200.0, 110.0)], 0.4, 0.5));
        x.extend((0..24_000).map(|_| rng.next() * 0.002));
        let (y, rep) = declick(&x, params(Strength::Strong), (true, true), &Progress::default()).unwrap();
        assert!(rep.clicks.iter().all(|g| g.end <= 24_000 || g.start >= 24_480), "burst touched: {:?}", rep.clicks);
        assert_eq!(&y[24_000..24_480], &x[24_000..24_480]);
    }

    #[test]
    fn fades_isolated_lip_noise_but_not_words() {
        let mut rng = Lcg(4);
        let mut x: Vec<f32> = (0..24_000).map(|_| rng.next() * 0.002).collect();
        // lip smack: a 25 ms wet, high-frequency burst (too long to be a click)
        let smack = x.len();
        let (mut h1, mut h2) = (Biquad::highpass(48_000.0, 2500.0, 0.7), Biquad::highpass(48_000.0, 2500.0, 0.7));
        x.extend((0..1_200).map(|i| {
            let env = (std::f32::consts::PI * i as f32 / 1_200.0).sin();
            h2.run(h1.run(rng.next() * 0.2)) * env + rng.next() * 0.002
        }));
        x.extend((0..9_600).map(|_| rng.next() * 0.002)); // 200 ms to the word
        let word = x.len();
        x.extend(vowel(130.0, &[(700.0, 90.0), (1200.0, 110.0)], 0.5, 0.5));
        x.extend((0..24_000).map(|_| rng.next() * 0.002));
        // a short but real word, alone in pauses (60 ms vowel)
        let short = x.len();
        x.extend(vowel(150.0, &[(500.0, 90.0), (1800.0, 110.0)], 0.06, 0.5));
        x.extend((0..24_000).map(|_| rng.next() * 0.002));
        let (y, rep) = declick(
            &x,
            DeclickParams { strength: Strength::Medium, lip_noises: true },
            (true, true),
            &Progress::default(),
        )
        .unwrap();
        assert!(rms(&y[smack..smack + 1_200]) < 0.3 * rms(&x[smack..smack + 1_200]), "smack still loud: {rep:?}");
        assert!(rep.clicks.is_empty(), "the smack is a lip noise, not a click: {rep:?}");
        assert_eq!(rep.lip_noises.len(), 1, "{rep:?}");
        // without the option, it stays
        let (z, _) = declick(&x, params(Strength::Medium), (true, true), &Progress::default()).unwrap();
        assert_eq!(z, x);
        assert_eq!(&y[word..word + 24_000], &x[word..word + 24_000]);
        assert!(rep.lip_noises.iter().all(|s| s.end <= short || s.start >= short + 2_880), "{rep:?}");
    }
}
