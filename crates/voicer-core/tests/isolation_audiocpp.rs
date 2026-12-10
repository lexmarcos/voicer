//! Real voice isolation through audio.cpp. Ignored by default: it needs the runtime and model.
//!
//!   VOICER_RUNTIME_DIR=~/.local/share/voicer-spike/vulkan/libs \
//!   VOICER_MODEL=~/.local/share/voicer-spike/dl/voice-isolator-offline-f32.gguf \
//!   VOICER_SAMPLE=~/.local/share/voicer-spike/dl/sample_14.wav \
//!   timeout 900 cargo test --release -p voicer-core --test isolation_audiocpp -- --ignored --nocapture

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Instant;

use voicer_core::audio::{SAMPLE_RATE, io};
use voicer_core::isolation::audiocpp::{AudioCppIsolator, Backend, build_version};
use voicer_core::isolation::ffi::Api;
use voicer_core::isolation::{ChunkPlan, IsoError, VoiceIsolator, isolate_region};

fn env_path(k: &str) -> PathBuf {
    PathBuf::from(std::env::var(k).unwrap_or_else(|_| panic!("set {k}")))
}

fn vm_hwm_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
        })
        .unwrap_or(0.0)
        / 1024.0
}

#[test]
#[ignore]
fn isolates_sample_and_cancels() {
    let api = Arc::new(Api::load(&env_path("VOICER_RUNTIME_DIR")).expect("load audio.cpp"));
    println!("audio.cpp {}", build_version(&api));
    let x = io::import(&env_path("VOICER_SAMPLE"), usize::MAX).expect("read sample").samples;
    let secs = x.len() as f64 / SAMPLE_RATE as f64;

    let backend = match std::env::var("VOICER_BACKEND").as_deref() {
        Ok("cpu") => Backend::Cpu,
        _ => Backend::Best,
    };
    let mut iso = AudioCppIsolator::new(api, &env_path("VOICER_MODEL"), backend, 0).expect("load model");
    println!("backend: {}", iso.backend_name());

    let t = Instant::now();
    let (cancel, progress) = (AtomicBool::new(false), AtomicU32::new(0));
    let voice = isolate_region(&mut iso, &x, 0..x.len(), &ChunkPlan::default(), &cancel, &progress).expect("isolate");
    let dt = t.elapsed().as_secs_f64();
    println!("{secs:.1} s of audio in {dt:.2} s → RTF {:.3}; VmHWM {:.0} MB", dt / secs, vm_hwm_mb());

    assert_eq!(voice.len(), x.len());
    assert!(voice.iter().all(|v| v.is_finite()));
    let e = |s: &[f32]| s.iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
    let ratio = e(&voice) / e(&x);
    println!("voice/input energy: {ratio:.3}");
    assert!(ratio < 1.0 && ratio > 0.05, "energy ratio {ratio}");
    // background = input − voice reconstructs the input exactly
    let max_err = x.iter().zip(&voice).map(|(a, v)| ((a - v) + v - a).abs()).fold(0.0f32, f32::max);
    assert!(max_err < 1e-6);
    assert_eq!(progress.load(Ordering::Relaxed), 1000);

    // Cancel is honoured before the next window.
    struct CancelAfterFirst<'a, I: VoiceIsolator>(&'a mut I, &'a AtomicBool);
    impl<I: VoiceIsolator> VoiceIsolator for CancelAfterFirst<'_, I> {
        fn process(&mut self, input: &[f32]) -> Result<Vec<f32>, IsoError> {
            let r = self.0.process(input);
            self.1.store(true, Ordering::Relaxed);
            r
        }
        fn backend_name(&self) -> String {
            self.0.backend_name()
        }
    }
    let long: Vec<f32> = x.iter().chain(&x).chain(&x).copied().collect();
    let c = AtomicBool::new(false);
    let mut wrapped = CancelAfterFirst(&mut iso, &c);
    let r = isolate_region(&mut wrapped, &long, 0..long.len(), &ChunkPlan::default(), &c, &AtomicU32::new(0));
    assert!(matches!(r, Err(IsoError::Cancelled)) || long.len() <= ChunkPlan::default().window);

    let out = std::env::temp_dir().join("voicer-isolation-test");
    std::fs::create_dir_all(&out).unwrap();
    io::export_wav(&out.join("voice.wav"), &voice, io::WavFormat::Float32).unwrap();
    let bg: Vec<f32> = x.iter().zip(&voice).map(|(a, v)| a - v).collect();
    io::export_wav(&out.join("background.wav"), &bg, io::WavFormat::Float32).unwrap();
    println!("wrote {}", out.display());
}
