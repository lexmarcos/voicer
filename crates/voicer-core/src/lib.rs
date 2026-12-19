//! Voicer core: everything that is not UI. Audio buffers, editing, waveform peaks, the take
//! library, downloads and voice isolation. Tests here never compile GPUI.

pub mod audio;
pub mod download;
pub mod dsp;
pub mod edit;
pub mod isolation;
pub mod library;
pub mod limits;
pub mod peaks;
