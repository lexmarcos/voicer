//! Voice isolation: a model-agnostic trait plus the window planner that drives it.
//!
//! The C ABI has no progress or cancel hook, so long regions are cut into overlapping windows
//! here: one `process` call per window, a cancel check between windows, and a linear crossfade
//! across each overlap. Every window also gets up to [`ChunkPlan::context`] samples of real
//! audio on each side (trimmed afterwards), so edges of a selection are not processed blind.

pub mod audiocpp;
pub mod components;
pub mod ffi;
pub mod worker;

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::audio::SAMPLE_RATE;
use crate::limits;

#[derive(Debug, Clone, thiserror::Error)]
pub enum IsoError {
    #[error("cancelado")]
    Cancelled,
    #[error("memória insuficiente: {0}")]
    OutOfMemory(String),
    #[error("{0}")]
    Runtime(String),
}

/// A 48 kHz mono voice isolator. Implementations live on one thread (the AI worker).
pub trait VoiceIsolator {
    /// Isolated voice for `input` (48 kHz mono); same length as `input`.
    fn process(&mut self, input: &[f32]) -> Result<Vec<f32>, IsoError>;
    fn backend_name(&self) -> String;
}

#[derive(Clone, Copy, Debug)]
pub struct ChunkPlan {
    /// Core window length in samples (the part kept from each call).
    pub window: usize,
    /// Overlap between consecutive core windows, crossfaded linearly.
    pub overlap: usize,
    /// Real audio added on each side of a window as context, then trimmed.
    pub context: usize,
}

impl Default for ChunkPlan {
    fn default() -> Self {
        let s = SAMPLE_RATE as usize;
        // 10 s + 2×1 s context = 12 s per call: audio.cpp's own offline window, so it runs each
        // call in one pass and we never crossfade twice.
        ChunkPlan { window: 10 * s, overlap: 2 * s, context: s }
    }
}

impl ChunkPlan {
    /// Largest input passed to a single `process` call.
    pub fn max_call_len(&self) -> usize {
        self.window + 2 * self.context
    }

    /// Core windows covering `0..n`: each starts `window - overlap` after the previous, and a
    /// window is added only while the previous one ends before `n`, so every overlap is exactly
    /// `overlap` long.
    pub fn windows(&self, n: usize) -> Vec<Range<usize>> {
        assert!(self.overlap < self.window, "overlap must be shorter than the window");
        let hop = self.window - self.overlap;
        let mut out = Vec::new();
        let mut start = 0;
        loop {
            let end = (start + self.window).min(n);
            out.push(start..end);
            if end >= n {
                break;
            }
            start += hop;
        }
        out
    }
}

/// Run `iso` over `src[region]` window by window. Returns the isolated voice for the region
/// (length `region.len()`). `progress` is written in permille after each window; `cancel` is
/// checked before each window.
pub fn isolate_region(
    iso: &mut dyn VoiceIsolator,
    src: &[f32],
    region: Range<usize>,
    plan: &ChunkPlan,
    cancel: &AtomicBool,
    progress: &AtomicU32,
) -> Result<Vec<f32>, IsoError> {
    assert!(region.end <= src.len());
    let n = region.len();
    assert!(n <= limits::MAX_TAKE_SAMPLES, "region larger than a take");
    assert!(plan.max_call_len() <= limits::MAX_ISOLATION_CALL_SAMPLES);
    progress.store(0, Ordering::Relaxed);
    let mut out = vec![0.0f32; n];
    if n == 0 {
        progress.store(1000, Ordering::Relaxed);
        return Ok(out);
    }
    let windows = plan.windows(n);
    let total = windows.len();
    let mut prev_end = 0usize;
    for (k, w) in windows.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(IsoError::Cancelled);
        }
        // Absolute positions in `src`, widened by real context on both sides.
        let (abs_s, abs_e) = (region.start + w.start, region.start + w.end);
        let ctx_s = abs_s.saturating_sub(plan.context);
        let ctx_e = (abs_e + plan.context).min(src.len());
        let y = iso.process(&src[ctx_s..ctx_e])?;
        if y.len() != ctx_e - ctx_s {
            return Err(IsoError::Runtime(format!("comprimento inesperado: {} (esperado {})", y.len(), ctx_e - ctx_s)));
        }
        let y = &y[abs_s - ctx_s..abs_e - ctx_s];

        // Overlap with the previous window: linear crossfade (weights sum to exactly 1).
        let ov = prev_end.saturating_sub(w.start).min(w.len());
        for i in 0..ov {
            let t = (i as f32 + 0.5) / ov as f32;
            let o = &mut out[w.start + i];
            *o = *o * (1.0 - t) + y[i] * t;
        }
        out[w.start + ov..w.end].copy_from_slice(&y[ov..]);
        prev_end = w.end;
        progress.store((((k + 1) * 1000) / total) as u32, Ordering::Relaxed);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mock {
        calls: usize,
        max_len: usize,
        gain: f32,
        cancel_after: Option<(usize, *const AtomicBool)>,
    }
    impl VoiceIsolator for Mock {
        fn process(&mut self, input: &[f32]) -> Result<Vec<f32>, IsoError> {
            self.calls += 1;
            self.max_len = self.max_len.max(input.len());
            if let Some((k, flag)) = self.cancel_after
                && self.calls == k
            {
                unsafe { &*flag }.store(true, Ordering::Relaxed);
            }
            Ok(input.iter().map(|x| x * self.gain).collect())
        }
        fn backend_name(&self) -> String {
            "mock".into()
        }
    }

    fn mock(gain: f32) -> Mock {
        Mock { calls: 0, max_len: 0, gain, cancel_after: None }
    }

    fn signal(n: usize) -> Vec<f32> {
        (0..n).map(|i| ((i as f32) * 0.01).sin()).collect()
    }

    #[test]
    fn windows_cover_and_overlap_exactly() {
        let p = ChunkPlan { window: 100, overlap: 20, context: 10 };
        for n in [1, 50, 100, 101, 180, 181, 1000, 1234] {
            let w = p.windows(n);
            assert_eq!(w[0].start, 0);
            assert_eq!(w.last().unwrap().end, n);
            for pair in w.windows(2) {
                assert_eq!(pair[0].end - pair[1].start, 20, "n={n} {w:?}");
            }
        }
    }

    #[test]
    fn identity_mock_reproduces_input_and_crossfade_sums_to_one() {
        let p = ChunkPlan { window: 1000, overlap: 200, context: 100 };
        let src = signal(10_000);
        for region in [0..10_000, 0..1, 123..4567, 9000..10_000, 5000..5999] {
            let mut m = mock(1.0);
            let (c, pr) = (AtomicBool::new(false), AtomicU32::new(0));
            let out = isolate_region(&mut m, &src, region.clone(), &p, &c, &pr).unwrap();
            assert_eq!(out.len(), region.len());
            let err = out.iter().zip(&src[region]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(err < 1e-6, "max error {err}");
            assert!(m.max_len <= p.max_call_len());
            assert_eq!(pr.load(Ordering::Relaxed), 1000);
        }
    }

    #[test]
    fn cancel_stops_before_next_window() {
        let p = ChunkPlan { window: 1000, overlap: 200, context: 0 };
        let src = signal(10_000);
        let c = AtomicBool::new(false);
        let pr = AtomicU32::new(0);
        let mut m = mock(1.0);
        m.cancel_after = Some((3, &c as *const _));
        let r = isolate_region(&mut m, &src, 0..10_000, &p, &c, &pr);
        assert!(matches!(r, Err(IsoError::Cancelled)));
        assert_eq!(m.calls, 3);
        let done = pr.load(Ordering::Relaxed);
        assert!(done > 0 && done < 1000);
    }

    #[test]
    fn progress_is_monotonic() {
        struct P<'a> {
            pr: &'a AtomicU32,
            last: u32,
        }
        impl VoiceIsolator for P<'_> {
            fn process(&mut self, input: &[f32]) -> Result<Vec<f32>, IsoError> {
                let v = self.pr.load(Ordering::Relaxed);
                assert!(v >= self.last);
                self.last = v;
                Ok(input.to_vec())
            }
            fn backend_name(&self) -> String {
                String::new()
            }
        }
        let pr = AtomicU32::new(0);
        let mut m = P { pr: &pr, last: 0 };
        let p = ChunkPlan { window: 500, overlap: 100, context: 50 };
        isolate_region(&mut m, &signal(20_000), 0..20_000, &p, &AtomicBool::new(false), &pr).unwrap();
        assert_eq!(pr.load(Ordering::Relaxed), 1000);
    }

    #[test]
    fn default_plan_fits_call_limit() {
        assert!(ChunkPlan::default().max_call_len() <= limits::MAX_ISOLATION_CALL_SAMPLES);
    }
}
