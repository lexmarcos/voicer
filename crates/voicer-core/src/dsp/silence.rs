//! Shorten long pauses without touching speech.
//!
//! The plan is made from [`analysis`](super::analysis) frames:
//! 1. frames are classified speech / non-speech with hysteresis, counting quiet high-frequency
//!    sounds (fricatives, breathy endings) as speech;
//! 2. only pauses at least `min_pause` long are touched — the short gaps inside a phrase
//!    (stop-consonant closures, breaths between words) never are;
//! 3. a pause is *shortened* to `keep_pause`, not deleted, so the rhythm of speech survives. What
//!    stays is split unevenly: more after the last word (decays, reverb, the end of a sentence)
//!    than before the next one, and never less than [`MIN_TAIL_S`] / [`MIN_HEAD_S`];
//! 4. each join is a 10 ms equal-power crossfade made *inside the removed stretch*, so the kept
//!    samples on either side are left bit-identical.
//!
//! If speech and background cannot be told apart, nothing is cut.
//!
//! Memory: the plan is one `Range` per cut; [`render`] allocates exactly the output.

use std::ops::Range;

use super::analysis::{self, FRAME, Levels, Profile};
use crate::audio::SAMPLE_RATE;

const SR: f32 = SAMPLE_RATE as f32;
/// Crossfade at each join (10 ms).
pub const XFADE: usize = SAMPLE_RATE as usize / 100;
/// Always keep at least this much after speech ends…
pub const MIN_TAIL_S: f32 = 0.06;
/// …and before it starts.
pub const MIN_HEAD_S: f32 = 0.04;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SilenceParams {
    /// Pauses shorter than this are left alone (seconds).
    pub min_pause: f32,
    /// What a long pause is shortened to (seconds).
    pub keep_pause: f32,
}

impl SilenceParams {
    pub const GENTLE: SilenceParams = SilenceParams { min_pause: 0.8, keep_pause: 0.45 };
    pub const NATURAL: SilenceParams = SilenceParams { min_pause: 0.5, keep_pause: 0.25 };
    pub const TIGHT: SilenceParams = SilenceParams { min_pause: 0.3, keep_pause: 0.12 };
}

impl Default for SilenceParams {
    fn default() -> Self {
        Self::NATURAL
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SilencePlan {
    /// Ranges removed, relative to the analysed slice. Sorted and disjoint.
    pub cuts: Vec<Range<usize>>,
    /// Samples the output is shorter by.
    pub removed: usize,
    /// Length of the analysed slice.
    pub len: usize,
    pub profile: Profile,
}

impl SilencePlan {
    pub fn separable(&self) -> bool {
        self.profile.separable()
    }

    pub fn out_len(&self) -> usize {
        self.len - self.removed
    }

    fn is_edge(&self, c: &Range<usize>) -> bool {
        c.start == 0 || c.end == self.len
    }
}

/// Plan the cuts for a slice of `len` samples measured as `levels`. `at_start` / `at_end` say
/// whether the slice begins / ends at the take boundary: only then are leading / trailing pauses
/// trimmed; otherwise the slice edge is treated like speech (there is audio beyond it).
pub fn plan(levels: &Levels, len: usize, params: SilenceParams, at_start: bool, at_end: bool) -> SilencePlan {
    let profile = Profile::of(levels);
    let mut plan = SilencePlan { cuts: Vec::new(), removed: 0, len, profile };
    if !profile.separable() || len == 0 {
        return plan;
    }
    let active = analysis::activity(levels, &profile);
    let runs = analysis::runs(&active);
    if !runs.iter().any(|r| r.2) {
        return plan; // no speech at all: never delete everything
    }
    let min_pause = (params.min_pause.max(0.05) * SR) as usize;
    let keep = params.keep_pause.max(0.0);
    let tail = ((keep * 0.55).max(MIN_TAIL_S) * SR) as usize;
    let head = ((keep * 0.45).max(MIN_HEAD_S) * SR) as usize;
    for &(fs, fe, speech) in &runs {
        if speech {
            continue;
        }
        let (ps, pe) = (fs * FRAME, (fe * FRAME).min(len));
        if pe - ps < min_pause {
            continue;
        }
        let leading = ps == 0 && at_start;
        let trailing = pe == len && at_end;
        let (c0, c1) = match (leading, trailing) {
            (true, true) => continue, // unreachable: there is speech somewhere
            (true, false) => (0, pe.saturating_sub(head)),
            (false, true) => (ps + tail, len),
            (false, false) => (ps + tail, pe.saturating_sub(head)),
        };
        let interior = !leading && !trailing;
        let min_cut = if interior { 2 * XFADE + FRAME } else { FRAME };
        if c1 <= c0 || c1 - c0 < min_cut {
            continue;
        }
        plan.removed += if interior { c1 - c0 - XFADE } else { c1 - c0 };
        plan.cuts.push(c0..c1);
    }
    plan
}

/// Build the shortened slice. Kept samples are copied untouched, except a 10 ms fade-in after a
/// trimmed lead and a 10 ms fade-out before a trimmed tail (both inside the kept pause).
pub fn render(x: &[f32], plan: &SilencePlan) -> Vec<f32> {
    assert_eq!(x.len(), plan.len);
    let mut out: Vec<f32> = Vec::with_capacity(plan.out_len());
    let mut pos = 0;
    let mut fade_in_at: Option<usize> = None;
    for c in &plan.cuts {
        if plan.is_edge(c) && c.start == 0 {
            pos = c.end;
            fade_in_at = Some(0);
            continue;
        }
        out.extend_from_slice(&x[pos..c.start]);
        if c.end == plan.len {
            let f = XFADE.min(out.len());
            let n = out.len();
            for i in 0..f {
                out[n - f + i] *= 1.0 - (i + 1) as f32 / f as f32;
            }
            pos = plan.len;
            break;
        }
        for i in 0..XFADE {
            let (go, gi) = super::xfade_gains((i as f32 + 0.5) / XFADE as f32, true);
            out.push(x[c.start + i] * go + x[c.end - XFADE + i] * gi);
        }
        pos = c.end;
    }
    out.extend_from_slice(&x[pos..]);
    if let Some(at) = fade_in_at {
        let f = XFADE.min(out.len() - at);
        for i in 0..f {
            out[at + i] *= i as f32 / f as f32;
        }
    }
    debug_assert_eq!(out.len(), plan.out_len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::analysis::levels;
    use crate::dsp::test_util::{Lcg, vowel};
    use crate::dsp::{Biquad, Progress};

    fn floor(n: usize, rng: &mut Lcg) -> Vec<f32> {
        (0..n).map(|_| rng.next() * 0.002).collect()
    }

    /// lead 0.7 s · word 0.6 s · pause 0.8 s · word 0.4 s · short gap 0.2 s · word 0.3 s · tail 0.7 s
    fn take() -> Vec<f32> {
        let mut rng = Lcg(11);
        let mut x = floor(33_600, &mut rng);
        x.extend(vowel(140.0, &[(700.0, 90.0), (1200.0, 110.0)], 0.6, 0.5));
        x.extend(floor(38_400, &mut rng));
        x.extend(vowel(150.0, &[(500.0, 90.0), (1700.0, 110.0)], 0.4, 0.5));
        x.extend(floor(9_600, &mut rng));
        x.extend(vowel(130.0, &[(400.0, 90.0), (2000.0, 110.0)], 0.3, 0.5));
        x.extend(floor(33_600, &mut rng));
        x
    }

    fn plan_of(x: &[f32], p: SilenceParams, s: bool, e: bool) -> (SilencePlan, Levels) {
        let l = levels(x, &Progress::default(), 0.0, 1.0).unwrap();
        (plan(&l, x.len(), p, s, e), l)
    }

    #[test]
    fn shortens_long_pauses_and_keeps_short_gaps() {
        let x = take();
        let (p, l) = plan_of(&x, SilenceParams::NATURAL, true, true);
        // lead, the 0.8 s pause and the tail; the 0.2 s gap is untouched
        assert_eq!(p.cuts.len(), 3, "{:?}", p.cuts);
        assert_eq!(p.cuts[0].start, 0);
        assert_eq!(p.cuts[2].end, x.len());
        // no cut overlaps a frame that is above the speech threshold in either band
        let thr = p.profile.threshold_db();
        for c in &p.cuts {
            let first = c.start / FRAME;
            for (i, lv) in l.full[first..c.end.div_ceil(FRAME)].iter().enumerate() {
                assert!(*lv < thr, "cut {c:?} hits speech at frame {}", first + i);
            }
        }
        let y = render(&x, &p);
        assert_eq!(y.len(), x.len() - p.removed);
        // the interior pause is now about keep_pause long
        let interior = &p.cuts[1];
        let left = interior.start - 33_600 - 28_800; // samples kept after word 1
        assert!(left >= (MIN_TAIL_S * SR) as usize);
    }

    #[test]
    fn kept_audio_is_untouched() {
        let x = take();
        let (p, _) = plan_of(&x, SilenceParams::TIGHT, false, false);
        let y = render(&x, &p);
        // every sample between cuts appears verbatim in the output, in order
        let mut out_pos = 0;
        let mut src_pos = 0;
        for c in &p.cuts {
            let seg = &x[src_pos..c.start];
            assert_eq!(&y[out_pos..out_pos + seg.len()], seg);
            out_pos += seg.len() + XFADE;
            src_pos = c.end;
        }
        assert_eq!(&y[out_pos..], &x[src_pos..]);
    }

    #[test]
    fn region_edges_are_not_trimmed_inside_a_take() {
        let x = take();
        let (p, _) = plan_of(&x, SilenceParams::NATURAL, false, false);
        assert!(p.cuts.iter().all(|c| c.start > 0 && c.end < x.len()), "{:?}", p.cuts);
    }

    #[test]
    fn quiet_word_ending_survives() {
        // vowel, then a soft "s" (−35 dB, above 4.5 kHz) for 150 ms, then a long pause, then a vowel
        let mut rng = Lcg(5);
        let mut x = floor(4_800, &mut rng);
        x.extend(vowel(120.0, &[(600.0, 80.0), (1100.0, 100.0)], 0.5, 0.5));
        let s_start = x.len();
        let (mut h1, mut h2) = (Biquad::highpass(48_000.0, 4500.0, 0.7), Biquad::highpass(48_000.0, 4500.0, 0.7));
        x.extend((0..7_200).map(|_| h2.run(h1.run(rng.next() * 0.04)) + rng.next() * 0.002));
        let s_end = x.len();
        x.extend(floor(48_000, &mut rng));
        x.extend(vowel(120.0, &[(600.0, 80.0), (1100.0, 100.0)], 0.5, 0.5));
        let (p, _) = plan_of(&x, SilenceParams::TIGHT, false, false);
        assert_eq!(p.cuts.len(), 1, "{:?}", p.cuts);
        assert!(p.cuts[0].start >= s_end, "cut {:?} eats the fricative {s_start}..{s_end}", p.cuts[0]);
    }

    #[test]
    fn digital_silence_pauses_with_a_faint_blip() {
        // Already-isolated audio: pauses are exact zeros (well over 10 % of the frames), and a
        // −70 dB blip sits in the middle of a 1.2 s pause. It must not split the pause.
        let mut rng = Lcg(8);
        let mut x = vec![0.0f32; 33_600];
        x.extend(vowel(140.0, &[(700.0, 90.0), (1200.0, 110.0)], 0.6, 0.5));
        let pause = x.len();
        x.extend(vec![0.0f32; 57_600]);
        for v in &mut x[pause + 27_840..pause + 28_800] {
            *v = rng.next() * 0.0005;
        }
        x.extend(vowel(150.0, &[(500.0, 90.0), (1700.0, 110.0)], 0.5, 0.5));
        x.extend(vec![0.0f32; 33_600]);
        let (p, _) = plan_of(&x, SilenceParams::NATURAL, false, false);
        let inside: Vec<_> = p.cuts.iter().filter(|c| c.start >= pause && c.end <= pause + 57_600).collect();
        assert_eq!(inside.len(), 1, "pause split: {:?} {:?}", p.cuts, p.profile);
        // one cut straight through the blip, leaving about keep_pause
        assert!(inside[0].start < pause + 27_840 && inside[0].end > pause + 28_800, "{inside:?}");
    }

    #[test]
    fn nothing_cut_when_noise_hides_speech() {
        let mut rng = Lcg(2);
        let x: Vec<f32> = (0..144_000).map(|_| rng.next() * 0.2).collect();
        let (p, _) = plan_of(&x, SilenceParams::TIGHT, true, true);
        assert!(!p.separable());
        assert!(p.cuts.is_empty());
        assert_eq!(render(&x, &p), x);
    }

    #[test]
    fn long_min_pause_cuts_nothing() {
        let x = take();
        let (p, _) = plan_of(&x, SilenceParams { min_pause: 5.0, keep_pause: 0.1 }, true, true);
        assert!(p.cuts.is_empty());
        assert_eq!(p.removed, 0);
    }
}
