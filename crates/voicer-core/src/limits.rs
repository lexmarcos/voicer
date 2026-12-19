//! Every memory ceiling in Voicer, in one place.
//!
//! Audio is 48 kHz mono f32 everywhere: 192 000 B/s = 11.52 MB/min = 691.2 MB/h.
//!
//! Worst-case resident memory with a 60-minute take open:
//!
//! | item                                   | bytes        |
//! |----------------------------------------|--------------|
//! | the take                               |   691.2 MB   |
//! | transient copy while applying an edit  |   691.2 MB   |
//! | undo + redo history                    |   256 MiB    |
//! | isolation *or* voice-tool preview      |   691.2 MB   |
//! | waveform peak cache                    |    64 MiB    |
//! | live-record columns, rings, buffers    |   < 10 MiB   |
//! | ≈ total (app)                          |  ≈ 2.4 GB    |
//! | + audio.cpp runtime while isolating    |  ≤ 3 GiB (measured: 506 MB peak, Vulkan, RTX 3080) |
//!
//! Only one preview exists at a time: opening a voice tool discards an isolation preview and vice
//! versa. A voice tool's preview is the processed region (same length for pitch and mouth noises;
//! pause shortening keeps only the list of cuts). Speed is computed when applied; slowing down to
//! 0.5× doubles the region, so its output is checked against the take limit before it starts.
//! The processing itself streams: its scratch stays under [`DSP_SCRATCH_BYTES`] per thread.
//!
//! Each limit below is enforced at the place that grows the buffer and has a test.

use crate::audio::SAMPLE_RATE;

const SR: usize = SAMPLE_RATE as usize;

/// Longest take: 60 min. Recording stops, import truncates and paste is refused past this.
pub const MAX_TAKE_SECONDS: usize = 60 * 60;
pub const MAX_TAKE_SAMPLES: usize = MAX_TAKE_SECONDS * SR;
pub const MAX_TAKE_BYTES: usize = MAX_TAKE_SAMPLES * 4;
const _: () = assert!(MAX_TAKE_SAMPLES == 172_800_000);
const _: () = assert!(MAX_TAKE_BYTES == 691_200_000);

/// Undo + redo history: Σ (old + new) samples × 4 bytes, oldest undo entries evicted first.
pub const UNDO_BUDGET_BYTES: usize = 256 * 1024 * 1024;

/// Waveform peak cache (LRU over takes). A pyramid costs ≈ n × 0.19 B, so 32.4 MB for 60 min.
pub const PEAK_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Input ring between the cpal callback and the recorder thread: 0.5 s at the device rate and
/// channel count, rounded up to a power of two, never more than 2^20 samples (4 MiB).
pub const INPUT_RING_SECONDS_X2: usize = 1; // 0.5 s, expressed as seconds × 2 to stay integral
pub const INPUT_RING_MAX_SAMPLES: usize = 1 << 20;

pub fn input_ring_capacity(device_rate: u32, channels: u16) -> usize {
    let want = (device_rate as usize * channels as usize * INPUT_RING_SECONDS_X2).div_ceil(2);
    want.next_power_of_two().min(INPUT_RING_MAX_SAMPLES)
}

/// Commands UI → audio thread, and retired sources audio thread → UI.
pub const COMMAND_RING: usize = 64;
pub const GARBAGE_RING: usize = 64;

/// Recording is staged in 1 s chunks; the chunk list is preallocated for a full take.
pub const RECORD_CHUNK_SAMPLES: usize = SR;
pub const RECORD_MAX_CHUNKS: usize = MAX_TAKE_SECONDS;

/// Live waveform while recording: 8192 columns × (min, max) f32 = 64 KiB (10 ms per column).
pub const LIVE_COLUMNS: usize = 8192;
pub const LIVE_COLUMN_SAMPLES: usize = SR / 100;

/// One call into the isolation runtime never sees more than 14 s of audio.
pub const MAX_ISOLATION_CALL_SAMPLES: usize = 14 * SR;

/// Voice tools: working memory besides input and output, per processing thread. The largest user
/// is the formant corrector (FFT plans and buffers, ≈ 100 KB) plus the sinc table (≈ 135 KB)
/// plus the input the resampler and corrector still hold (≤ 64 Ki + 32 Ki samples).
pub const DSP_SCRATCH_BYTES: usize = 1024 * 1024;

/// Pause shortening and lip-noise detection keep two levels per 10 ms frame: 2.88 MB for 60 min.
pub const DSP_FRAME_SAMPLES: usize = SR / 100;
pub const DSP_LEVELS_BYTES: usize = MAX_TAKE_SECONDS * 100 * 2 * 4;

/// Streaming I/O buffers (download, export, autosave).
pub const IO_BUFFER_BYTES: usize = 64 * 1024;

/// Toasts: queued, and visible at once.
pub const TOAST_QUEUE: usize = 8;
pub const TOAST_VISIBLE: usize = 3;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_ring_is_bounded() {
        assert_eq!(input_ring_capacity(48_000, 1), 32_768);
        assert_eq!(input_ring_capacity(44_100, 2), 65_536);
        assert_eq!(input_ring_capacity(384_000, 32), INPUT_RING_MAX_SAMPLES);
        assert!(input_ring_capacity(u32::MAX, u16::MAX) <= INPUT_RING_MAX_SAMPLES);
    }

    #[test]
    fn dsp_levels_cost_under_3m() {
        assert_eq!(DSP_LEVELS_BYTES, 2_880_000);
        assert_eq!(DSP_FRAME_SAMPLES, crate::dsp::analysis::FRAME);
    }

    #[test]
    fn dsp_scratch_is_bounded() {
        // sinc table at the steepest ratio (one octave up) + one formant frame set
        let sinc_table = 513 * 2 * (16.0f64 / (0.5 * 0.94)).ceil() as usize * 4;
        let formant = 2048 * 4 * 2 + 1025 * 8 * 5 + 1025 * 4 * 2;
        let pending = ((1 << 16) + (1 << 15)) * 4;
        assert!(sinc_table + formant + pending < DSP_SCRATCH_BYTES, "{}", sinc_table + formant + pending);
    }

    #[test]
    fn live_columns_cost_64k() {
        assert_eq!(LIVE_COLUMNS * 2 * 4, 64 * 1024);
    }
}
