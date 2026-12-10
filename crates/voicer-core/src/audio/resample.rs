//! Mono streaming resampler around rubato's FFT resampler.
//!
//! The same type serves file import (any rate → 48 kHz), recording (device rate → 48 kHz) and
//! playback (48 kHz → device rate). All buffers are allocated in `new`; `push` and `finish`
//! never allocate, so it is safe on the audio thread.
//!
//! Memory: `chunk` input samples + `output_frames_max` output samples + rubato's FFT state
//! (a few × chunk); about 50 KiB for the default 1024-sample chunk.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Resampler};

pub const DEFAULT_CHUNK: usize = 1024;

pub struct StreamResampler {
    inner: Option<Fft<f32>>, // None = same rate, pass through
    ratio: f64,
    pending: Vec<f32>,
    filled: usize,
    out: Vec<f32>,
    skip: usize, // resampler delay still to drop from the head of the output
    in_total: u64,
    out_total: u64,
}

impl StreamResampler {
    pub fn new(in_rate: u32, out_rate: u32, chunk: usize) -> Self {
        assert!(in_rate > 0 && out_rate > 0 && chunk > 0);
        if in_rate == out_rate {
            return StreamResampler {
                inner: None,
                ratio: 1.0,
                pending: Vec::new(),
                filled: 0,
                out: Vec::new(),
                skip: 0,
                in_total: 0,
                out_total: 0,
            };
        }
        let fft = Fft::<f32>::new(in_rate as usize, out_rate as usize, chunk, 1, FixedSync::Input)
            .expect("valid resampler parameters");
        let out = vec![0.0; fft.output_frames_max()];
        let skip = fft.output_delay();
        StreamResampler {
            pending: vec![0.0; fft.input_frames_max()],
            inner: Some(fft),
            ratio: out_rate as f64 / in_rate as f64,
            filled: 0,
            out,
            skip,
            in_total: 0,
            out_total: 0,
        }
    }

    pub fn is_passthrough(&self) -> bool {
        self.inner.is_none()
    }

    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    /// Feed input; resampled output is handed to `emit` in pieces.
    pub fn push(&mut self, mut input: &[f32], emit: &mut impl FnMut(&[f32])) {
        self.in_total += input.len() as u64;
        if self.inner.is_none() {
            self.out_total += input.len() as u64;
            emit(input);
            return;
        }
        while !input.is_empty() {
            let room = self.pending.len() - self.filled;
            let take = room.min(input.len());
            self.pending[self.filled..self.filled + take].copy_from_slice(&input[..take]);
            self.filled += take;
            input = &input[take..];
            if self.filled == self.pending.len() {
                self.run_chunk(usize::MAX, emit);
            }
        }
    }

    /// Flush the tail. After this the total output is exactly `round(in_total × ratio)`.
    pub fn finish(&mut self, emit: &mut impl FnMut(&[f32])) {
        if self.inner.is_none() {
            return;
        }
        let expected = (self.in_total as f64 * self.ratio).round() as u64;
        let mut guard = 0;
        while self.out_total < expected && guard < 64 {
            self.pending[self.filled..].fill(0.0);
            self.filled = self.pending.len();
            self.run_chunk((expected - self.out_total) as usize, emit);
            guard += 1;
        }
    }

    fn run_chunk(&mut self, limit: usize, emit: &mut impl FnMut(&[f32])) {
        let fft = self.inner.as_mut().expect("resampling");
        let n_in = self.pending.len();
        let n_out = self.out.len();
        let input = InterleavedSlice::new(&self.pending[..], 1, n_in).expect("input adapter");
        let mut output = InterleavedSlice::new_mut(&mut self.out[..], 1, n_out).expect("output adapter");
        let (_, produced) = fft.process_into_buffer(&input, &mut output, None).expect("resample chunk");
        self.filled = 0;
        let mut out = &self.out[..produced];
        let drop = self.skip.min(out.len());
        self.skip -= drop;
        out = &out[drop..];
        let out = &out[..out.len().min(limit)];
        self.out_total += out.len() as u64;
        if !out.is_empty() {
            emit(out);
        }
    }

    pub fn reset(&mut self) {
        if let Some(f) = self.inner.as_mut() {
            f.reset();
            self.skip = f.output_delay();
        }
        self.filled = 0;
        self.in_total = 0;
        self.out_total = 0;
    }
}

/// Resample a whole mono clip.
pub fn resample(input: &[f32], in_rate: u32, out_rate: u32) -> Vec<f32> {
    if in_rate == out_rate {
        return input.to_vec();
    }
    let mut r = StreamResampler::new(in_rate, out_rate, DEFAULT_CHUNK);
    let mut out = Vec::with_capacity((input.len() as f64 * r.ratio()).ceil() as usize + 16);
    let mut emit = |s: &[f32]| out.extend_from_slice(s);
    r.push(input, &mut emit);
    r.finish(&mut emit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn sine(freq: f32, rate: u32, secs: f32, amp: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize).map(|i| amp * (TAU * freq * i as f32 / rate as f32).sin()).collect()
    }

    /// Estimate frequency by counting zero crossings of the steady middle part.
    fn freq_of(x: &[f32], rate: u32) -> f32 {
        let m = &x[x.len() / 4..3 * x.len() / 4];
        let crossings = m.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        crossings as f32 / (m.len() as f32 / rate as f32)
    }

    fn rms(x: &[f32]) -> f32 {
        let m = &x[x.len() / 4..3 * x.len() / 4];
        (m.iter().map(|v| v * v).sum::<f32>() / m.len() as f32).sqrt()
    }

    #[test]
    fn upsample_keeps_frequency_amplitude_and_length() {
        let x = sine(1000.0, 44_100, 1.0, 0.5);
        let y = resample(&x, 44_100, 48_000);
        assert_eq!(y.len(), 48_000);
        assert!((freq_of(&y, 48_000) - 1000.0).abs() <= 2.5, "freq {}", freq_of(&y, 48_000));
        let db = 20.0 * (rms(&y) / rms(&x)).log10();
        assert!(db.abs() < 0.1, "gain {db} dB");
    }

    #[test]
    fn downsample_is_aligned() {
        let x = sine(440.0, 48_000, 0.5, 0.8);
        let y = resample(&x, 48_000, 44_100);
        assert_eq!(y.len(), 22_050);
        // Delay is compensated: the waveform lines up with a direct 44.1 kHz render.
        let want = sine(440.0, 44_100, 0.5, 0.8);
        let err = y[2000..20_000].iter().zip(&want[2000..20_000]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(err < 0.01, "max error {err}");
    }

    #[test]
    fn same_rate_is_passthrough() {
        let x = sine(100.0, 48_000, 0.1, 1.0);
        assert_eq!(resample(&x, 48_000, 48_000), x);
    }

    #[test]
    fn streaming_in_odd_pieces_matches_whole() {
        let x = sine(300.0, 32_000, 0.7, 0.7);
        let whole = resample(&x, 32_000, 48_000);
        let mut r = StreamResampler::new(32_000, 48_000, DEFAULT_CHUNK);
        let mut out = Vec::new();
        let mut emit = |s: &[f32]| out.extend_from_slice(s);
        for piece in x.chunks(97) {
            r.push(piece, &mut emit);
        }
        r.finish(&mut emit);
        assert_eq!(out, whole);
    }
}
