//! Audio primitives. Inside Voicer all audio is 48 kHz mono f32 (the isolation model's native
//! format); conversion happens only at device and file boundaries.

pub mod io;
pub mod meter;
pub mod resample;

use std::ops::{Deref, Range};
use std::sync::Arc;

pub const SAMPLE_RATE: u32 = 48_000;

/// Immutable, cheaply clonable sample buffer.
#[derive(Clone, Default)]
pub struct AudioBuffer(Arc<[f32]>);

impl AudioBuffer {
    pub fn new(samples: Vec<f32>) -> Self {
        AudioBuffer(samples.into())
    }

    pub fn empty() -> Self {
        AudioBuffer(Arc::from([] as [f32; 0]))
    }

    /// Build a buffer of `len` samples in place, without an intermediate Vec copy.
    pub fn build(len: usize, fill: impl FnOnce(&mut [f32])) -> Self {
        let mut arc: Arc<[f32]> = Arc::from(vec![0.0f32; len]);
        fill(Arc::get_mut(&mut arc).expect("fresh Arc is unique"));
        AudioBuffer(arc)
    }

    pub fn slice(&self, r: Range<usize>) -> AudioBuffer {
        AudioBuffer::new(self.0[r].to_vec())
    }

    pub fn bytes(&self) -> usize {
        self.0.len() * 4
    }

    pub fn ptr_eq(&self, other: &AudioBuffer) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn seconds(&self) -> f64 {
        self.0.len() as f64 / SAMPLE_RATE as f64
    }
}

impl Deref for AudioBuffer {
    type Target = [f32];
    fn deref(&self) -> &[f32] {
        &self.0
    }
}

impl std::fmt::Debug for AudioBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AudioBuffer({} samples)", self.0.len())
    }
}

/// Format samples at 48 kHz as `m:ss.mmm` (or `h:mm:ss.mmm`).
pub fn format_time(samples: u64, millis: bool) -> String {
    let total_ms = samples * 1000 / SAMPLE_RATE as u64;
    let (h, m, s, ms) = (total_ms / 3_600_000, total_ms / 60_000 % 60, total_ms / 1000 % 60, total_ms % 1000);
    match (h > 0, millis) {
        (true, true) => format!("{h}:{m:02}:{s:02}.{ms:03}"),
        (true, false) => format!("{h}:{m:02}:{s:02}"),
        (false, true) => format!("{m}:{s:02}.{ms:03}"),
        (false, false) => format!("{m}:{s:02}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn time_format() {
        assert_eq!(format_time(0, true), "0:00.000");
        assert_eq!(format_time(48_000 * 83 + 24_000, true), "1:23.500");
        assert_eq!(format_time(48_000 * 3_725, false), "1:02:05");
    }
}
