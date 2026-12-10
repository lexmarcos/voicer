//! File import (any format symphonia decodes → 48 kHz mono) and WAV export.
//!
//! Import decodes packet by packet, downmixes and resamples as it goes, so the only large
//! allocation is the 48 kHz output, capped at `cap` samples (normally a take's maximum).
//! Export streams from the buffer through hound's buffered writer.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use super::SAMPLE_RATE;
use super::resample::{DEFAULT_CHUNK, StreamResampler};

#[derive(Debug, thiserror::Error)]
pub enum IoError {
    #[error("não foi possível abrir o arquivo: {0}")]
    Open(#[from] std::io::Error),
    #[error("formato de arquivo não suportado")]
    Unsupported,
    #[error("o arquivo não tem áudio")]
    NoAudio,
    #[error("erro ao decodificar: {0}")]
    Decode(String),
    #[error("erro ao gravar WAV: {0}")]
    Wav(#[from] hound::Error),
}

#[derive(Debug)]
pub struct Imported {
    /// 48 kHz mono samples.
    pub samples: Vec<f32>,
    pub source_rate: u32,
    pub source_channels: usize,
    /// True when the file was longer than `cap` and was cut.
    pub truncated: bool,
}

/// Decode `path` into 48 kHz mono, keeping at most `cap` output samples.
pub fn import(path: &Path, cap: usize) -> Result<Imported, IoError> {
    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|_| IoError::Unsupported)?;
    let track = format.default_track(TrackType::Audio).ok_or(IoError::NoAudio)?;
    let track_id = track.id;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or(IoError::NoAudio)?.clone();
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|_| IoError::Unsupported)?;

    let mut samples: Vec<f32> = Vec::new();
    let mut truncated = false;
    let mut interleaved: Vec<f32> = Vec::new();
    let mut mono: Vec<f32> = Vec::new();
    let mut resampler: Option<StreamResampler> = None;
    let (mut source_rate, mut source_channels) = (params.sample_rate.unwrap_or(SAMPLE_RATE), 1usize);

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(IoError::Decode(e.to_string())),
        };
        if packet.track_id != track_id {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            Err(SymError::DecodeError(_)) => continue, // skip a corrupt packet, as players do
            Err(e) => return Err(IoError::Decode(e.to_string())),
        };
        let spec = buf.spec();
        let ch = spec.channels().count().max(1);
        if resampler.is_none() {
            source_rate = spec.rate();
            source_channels = ch;
            let r = StreamResampler::new(source_rate, SAMPLE_RATE, DEFAULT_CHUNK);
            // Reserve the expected output once (bounded by the cap) to avoid regrowth copies.
            if let Some(frames) = format.default_track(TrackType::Audio).and_then(|t| t.num_frames) {
                samples.reserve(((frames as f64 * r.ratio()).ceil() as usize).min(cap));
            }
            resampler = Some(r);
        }
        interleaved.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut interleaved[..]);
        downmix_into(&interleaved, ch, &mut mono);

        let r = resampler.as_mut().unwrap();
        r.push(&mono, &mut |s: &[f32]| push_capped(&mut samples, s, cap, &mut truncated));
        if truncated {
            break;
        }
    }
    if let Some(r) = resampler.as_mut() {
        if !truncated {
            r.finish(&mut |s: &[f32]| push_capped(&mut samples, s, cap, &mut truncated));
        }
    } else {
        return Err(IoError::NoAudio);
    }
    samples.shrink_to_fit();
    Ok(Imported { samples, source_rate, source_channels, truncated })
}

fn push_capped(dst: &mut Vec<f32>, s: &[f32], cap: usize, truncated: &mut bool) {
    let room = cap.saturating_sub(dst.len());
    if s.len() > room {
        *truncated = true;
    }
    dst.extend_from_slice(&s[..s.len().min(room)]);
}

/// Average interleaved channels into `out` (resized to the frame count).
pub fn downmix_into(interleaved: &[f32], channels: usize, out: &mut Vec<f32>) {
    if channels == 1 {
        out.clear();
        out.extend_from_slice(interleaved);
        return;
    }
    let frames = interleaved.len() / channels;
    out.resize(frames, 0.0);
    let inv = 1.0 / channels as f32;
    for (o, f) in out.iter_mut().zip(interleaved.chunks_exact(channels)) {
        *o = f.iter().sum::<f32>() * inv;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum WavFormat {
    Pcm16,
    #[default]
    Pcm24,
    Float32,
}

impl WavFormat {
    fn spec(self) -> hound::WavSpec {
        let (bits_per_sample, sample_format) = match self {
            WavFormat::Pcm16 => (16, hound::SampleFormat::Int),
            WavFormat::Pcm24 => (24, hound::SampleFormat::Int),
            WavFormat::Float32 => (32, hound::SampleFormat::Float),
        };
        hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample, sample_format }
    }
}

/// Write 48 kHz mono `samples` to `path` (via a temp file + rename, so a crash never leaves a
/// half-written file in place).
pub fn export_wav(path: &Path, samples: &[f32], format: WavFormat) -> Result<(), IoError> {
    let tmp = path.with_extension("wav.part");
    {
        let file = BufWriter::with_capacity(crate::limits::IO_BUFFER_BYTES, File::create(&tmp)?);
        let mut w = hound::WavWriter::new(file, format.spec())?;
        match format {
            WavFormat::Pcm16 => {
                for &s in samples {
                    w.write_sample((s.clamp(-1.0, 1.0) * 32767.0).round() as i16)?;
                }
            }
            WavFormat::Pcm24 => {
                for &s in samples {
                    w.write_sample((s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32)?;
                }
            }
            WavFormat::Float32 => {
                for &s in samples {
                    w.write_sample(s)?;
                }
            }
        }
        w.finalize()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("voicer-io-test-{}-{}", std::process::id(), rand_suffix()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn rand_suffix() -> u64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64
    }

    fn tone(n: usize) -> Vec<f32> {
        (0..n).map(|i| 0.5 * (i as f32 * 0.05).sin()).collect()
    }

    #[test]
    fn roundtrip_all_formats() {
        let d = tmpdir();
        let x = tone(48_000);
        for (fmt, tol) in
            [(WavFormat::Pcm16, 1.0 / 32767.0), (WavFormat::Pcm24, 1.0 / 8_388_607.0), (WavFormat::Float32, 0.0)]
        {
            let p = d.join(format!("{fmt:?}.wav"));
            export_wav(&p, &x, fmt).unwrap();
            let y = import(&p, usize::MAX).unwrap();
            assert_eq!(y.samples.len(), x.len());
            assert!(!y.truncated);
            let err = x.iter().zip(&y.samples).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(err <= tol * 1.01, "{fmt:?}: {err}");
        }
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn import_truncates_at_cap() {
        let d = tmpdir();
        let p = d.join("long.wav");
        export_wav(&p, &tone(5 * 48_000), WavFormat::Float32).unwrap();
        let y = import(&p, 48_000).unwrap();
        assert_eq!(y.samples.len(), 48_000);
        assert!(y.truncated);
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn stereo_44k_is_downmixed_and_resampled() {
        let d = tmpdir();
        let p = d.join("st.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&p, spec).unwrap();
        for i in 0..44_100 {
            let s = (0.4 * (i as f32 * 0.03).sin() * 32767.0) as i16;
            w.write_sample(s).unwrap();
            w.write_sample(-s).unwrap(); // L and R cancel when averaged
        }
        w.finalize().unwrap();
        let y = import(&p, usize::MAX).unwrap();
        assert_eq!(y.source_rate, 44_100);
        assert_eq!(y.source_channels, 2);
        assert_eq!(y.samples.len(), 48_000);
        assert!(y.samples.iter().all(|v| v.abs() < 1e-3));
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn garbage_is_unsupported() {
        let d = tmpdir();
        let p = d.join("x.wav");
        std::fs::write(&p, b"definitely not audio").unwrap();
        assert!(import(&p, usize::MAX).is_err());
        std::fs::remove_dir_all(d).ok();
    }
}
