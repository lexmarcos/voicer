//! Phase-1 gate: load audio.cpp from an arbitrary directory, isolate a file, measure.
//!
//! usage: spike_isolate <lib_dir> <model.gguf> <input> <out_dir> [best|vulkan|cpu] [whole|windowed]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::time::Instant;

use voicer_core::audio::{SAMPLE_RATE, io};
use voicer_core::isolation::audiocpp::{AudioCppIsolator, Backend, build_version};
use voicer_core::isolation::ffi::Api;
use voicer_core::isolation::{ChunkPlan, VoiceIsolator, isolate_region};

fn vm_hwm_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .map(|l| l.split_whitespace().nth(1).unwrap().parse::<f64>().unwrap() / 1024.0)
        })
        .unwrap_or(0.0)
}

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let (lib, model, input, out) = (&a[1], &a[2], &a[3], std::path::Path::new(&a[4]));
    let backend = match a.get(5).map(|s| s.as_str()) {
        Some("cpu") => Backend::Cpu,
        Some("vulkan") => Backend::Gpu,
        _ => Backend::Best,
    };
    let whole = a.get(6).map(|s| s == "whole").unwrap_or(false);
    std::fs::create_dir_all(out)?;

    let t = Instant::now();
    let api = Arc::new(Api::load(std::path::Path::new(lib))?);
    println!("loaded {} in {:?}, RSS {:.0} MB", build_version(&api), t.elapsed(), vm_hwm_mb());

    let x = io::import(std::path::Path::new(input), usize::MAX)?;
    let secs = x.samples.len() as f64 / SAMPLE_RATE as f64;
    println!("input: {:.2} s (src {} Hz × {} ch)", secs, x.source_rate, x.source_channels);

    let t = Instant::now();
    let mut iso = AudioCppIsolator::new(api.clone(), std::path::Path::new(model), backend, 0)?;
    println!("model+session in {:?} on [{}], RSS {:.0} MB", t.elapsed(), iso.backend_name(), vm_hwm_mb());

    // Warm-up call (graph build) so the RTF below reflects steady state.
    let t = Instant::now();
    let _ = iso.process(&x.samples[..SAMPLE_RATE as usize])?;
    println!("warm-up 1 s in {:?}", t.elapsed());

    let t = Instant::now();
    let voice = if whole {
        iso.process(&x.samples)?
    } else {
        isolate_region(
            &mut iso,
            &x.samples,
            0..x.samples.len(),
            &ChunkPlan::default(),
            &AtomicBool::new(false),
            &AtomicU32::new(0),
        )?
    };
    let dt = t.elapsed().as_secs_f64();
    println!(
        "isolated ({}) in {:.2} s → RTF {:.3}, VmHWM {:.0} MB",
        if whole { "whole" } else { "windowed" },
        dt,
        dt / secs,
        vm_hwm_mb()
    );

    assert_eq!(voice.len(), x.samples.len(), "length");
    assert!(voice.iter().all(|v| v.is_finite()), "non-finite output");
    let e = |s: &[f32]| s.iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
    println!("energy ratio voice/input: {:.3}", e(&voice) / e(&x.samples));

    // Alignment: lag of max cross-correlation between voice and input within ±200 samples.
    let n = voice.len().min(5 * SAMPLE_RATE as usize);
    let best = (-200i64..=200)
        .map(|lag| {
            let c: f64 = (200..n - 200).map(|i| voice[i] as f64 * x.samples[(i as i64 + lag) as usize] as f64).sum();
            (lag, c)
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
        .unwrap();
    println!("xcorr peak at lag {} samples", best.0);

    let bg: Vec<f32> = x.samples.iter().zip(&voice).map(|(a, b)| a - b).collect();
    let tag = if whole { "whole" } else { "windowed" };
    io::export_wav(&out.join(format!("voice_{tag}.wav")), &voice, io::WavFormat::Float32)?;
    io::export_wav(&out.join(format!("background_{tag}.wav")), &bg, io::WavFormat::Float32)?;
    Ok(())
}
