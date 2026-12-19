//! Run the voice tools on a real recording and print what they would do.
//!
//!     cargo run --release -p voicer-core --example voice_tools -- <file.wav> [out_dir]
//!
//! Read-only on the input. With `out_dir`, writes the processed versions there as WAV so they can
//! be inspected or auditioned.

use std::path::PathBuf;
use std::time::Instant;

use voicer_core::audio::io::{self, WavFormat};
use voicer_core::audio::{AudioBuffer, SAMPLE_RATE, format_time};
use voicer_core::dsp::Progress;
use voicer_core::dsp::analysis::{self, Profile};
use voicer_core::dsp::declick::{DeclickParams, Strength, declick};
use voicer_core::dsp::pitch::{change_speed, shift};
use voicer_core::dsp::silence::{self, SilenceParams};

fn t(samples: usize) -> String {
    format_time(samples as u64, true)
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let input = PathBuf::from(args.next().expect("usage: voice_tools <file> [out_dir]"));
    let out_dir = args.next().map(PathBuf::from);
    let x = io::import(&input, voicer_core::limits::MAX_TAKE_SAMPLES)?.samples;
    println!("{}: {} ({} samples)", input.display(), t(x.len()), x.len());
    let p = Progress::default();
    let save = |name: &str, y: &[f32]| -> anyhow::Result<()> {
        if let Some(d) = &out_dir {
            io::export_wav(&d.join(name), &AudioBuffer::new(y.to_vec()), WavFormat::Pcm16)?;
        }
        Ok(())
    };

    let t0 = Instant::now();
    let lv = analysis::levels(&x, &p, 0.0, 1.0)?;
    let prof = Profile::of(&lv);
    let act = analysis::activity(&lv, &prof);
    let speech = act.iter().filter(|a| **a).count();
    println!(
        "\nanalysis ({:.0} ms): floor {:.1} dB, speech {:.1} dB, threshold {:.1} dB, high floor {:.1} / speech {:.1}, \
         separable {}, speech frames {:.0}%",
        t0.elapsed().as_secs_f64() * 1e3,
        prof.floor_db,
        prof.speech_db,
        prof.threshold_db(),
        prof.high_floor_db,
        prof.high_speech_db,
        prof.separable(),
        100.0 * speech as f64 / act.len() as f64
    );
    let runs = analysis::runs(&act);
    let pauses: Vec<f32> = runs.iter().filter(|r| !r.2).map(|r| (r.1 - r.0) as f32 / 100.0).collect();
    println!("  non-speech runs (s): {:?}", pauses.iter().map(|p| format!("{p:.2}")).collect::<Vec<_>>());

    for (name, params) in
        [("gentle", SilenceParams::GENTLE), ("natural", SilenceParams::NATURAL), ("tight", SilenceParams::TIGHT)]
    {
        let plan = silence::plan(&lv, x.len(), params, true, true);
        let y = silence::render(&x, &plan);
        println!(
            "\nsilence/{name}: {} cuts, {} → {} (−{:.1} s)",
            plan.cuts.len(),
            t(x.len()),
            t(y.len()),
            plan.removed as f64 / SAMPLE_RATE as f64
        );
        for c in &plan.cuts {
            print!("  [{}–{}]", t(c.start), t(c.end));
        }
        println!();
        save(&format!("silence-{name}.wav"), &y)?;
    }

    for (name, strength) in [("light", Strength::Light), ("medium", Strength::Medium), ("strong", Strength::Strong)] {
        let t0 = Instant::now();
        let (y, rep) = declick(&x, DeclickParams { strength, lip_noises: true }, (true, true), &p)?;
        println!(
            "\ndeclick/{name} ({:.0} ms): {} clicks, {} lip noises",
            t0.elapsed().as_secs_f64() * 1e3,
            rep.clicks.len(),
            rep.lip_noises.len()
        );
        for c in rep.clicks.iter().take(40) {
            print!("  {}({}ms)", t(c.start), (c.end - c.start) * 1000 / SAMPLE_RATE as usize);
        }
        if rep.clicks.len() > 40 {
            print!("  …");
        }
        println!();
        for c in &rep.lip_noises {
            print!("  lip {}({}ms)", t(c.start), (c.end - c.start) * 1000 / SAMPLE_RATE as usize);
        }
        println!();
        save(&format!("declick-{name}.wav"), &y)?;
        let diff: Vec<f32> = x.iter().zip(&y).map(|(a, b)| a - b).collect();
        save(&format!("declick-{name}-removed.wav"), &diff)?;
    }

    for st in [-4.0f32, 3.0] {
        for preserve in [true, false] {
            let t0 = Instant::now();
            let y = shift(&x, st, preserve, &p)?;
            println!(
                "\npitch {st:+} st, timbre {preserve}: {:.2} s for {} ({:.0}× realtime)",
                t0.elapsed().as_secs_f64(),
                t(x.len()),
                x.len() as f64 / SAMPLE_RATE as f64 / t0.elapsed().as_secs_f64()
            );
            save(&format!("pitch{st:+}-{}.wav", if preserve { "timbre" } else { "plain" }), &y)?;
        }
    }
    for sp in [0.8f64, 1.25, 1.5] {
        let t0 = Instant::now();
        let y = change_speed(&x, sp, true, &p)?;
        println!(
            "\nspeed {sp}×: {} → {} in {:.2} s ({:.0}× realtime)",
            t(x.len()),
            t(y.len()),
            t0.elapsed().as_secs_f64(),
            x.len() as f64 / SAMPLE_RATE as f64 / t0.elapsed().as_secs_f64()
        );
        save(&format!("speed-{sp}.wav"), &y)?;
    }
    Ok(())
}
