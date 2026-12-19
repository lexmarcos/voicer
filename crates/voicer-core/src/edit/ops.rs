//! Edit operations. Each returns the [`Splice`] to apply, or an error the UI shows as a toast.

use std::ops::Range;

use super::Splice;
use crate::audio::AudioBuffer;
use crate::limits::MAX_TAKE_SAMPLES;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EditError {
    #[error("Selecione um trecho primeiro")]
    NoSelection,
    #[error("A gravação passaria do limite de 60 minutos")]
    TooLong,
    #[error("Não há nada para colar")]
    EmptyClipboard,
}

fn need(r: &Range<usize>) -> Result<(), EditError> {
    if r.is_empty() { Err(EditError::NoSelection) } else { Ok(()) }
}

fn transform(buf: &AudioBuffer, r: Range<usize>, label: &'static str, f: impl Fn(usize, f32) -> f32) -> Splice {
    let src = &buf[r.clone()];
    let new = AudioBuffer::build(src.len(), |out| {
        for (i, (o, &x)) in out.iter_mut().zip(src).enumerate() {
            *o = f(i, x);
        }
    });
    Splice::replace(buf, r, new, label)
}

pub fn delete(buf: &AudioBuffer, r: Range<usize>) -> Result<Splice, EditError> {
    need(&r)?;
    Ok(Splice::replace(buf, r, AudioBuffer::empty(), "Excluir"))
}

/// Keep only `r`. Expressed as one splice over the whole buffer.
pub fn trim_to(buf: &AudioBuffer, r: Range<usize>) -> Result<Splice, EditError> {
    need(&r)?;
    let keep = buf.slice(r);
    Ok(Splice::replace(buf, 0..buf.len(), keep, "Cortar para seleção"))
}

/// Insert `clip` at `at`, replacing `replace` when it is non-empty (paste over a selection).
pub fn paste(buf: &AudioBuffer, at: usize, replace: Range<usize>, clip: &AudioBuffer) -> Result<Splice, EditError> {
    if clip.is_empty() {
        return Err(EditError::EmptyClipboard);
    }
    let range = if replace.is_empty() { at..at } else { replace };
    if buf.len() - range.len() + clip.len() > MAX_TAKE_SAMPLES {
        return Err(EditError::TooLong);
    }
    Ok(Splice::replace(buf, range, clip.clone(), "Colar"))
}

pub fn insert_silence(buf: &AudioBuffer, at: usize, samples: usize) -> Result<Splice, EditError> {
    if buf.len() + samples > MAX_TAKE_SAMPLES {
        return Err(EditError::TooLong);
    }
    Ok(Splice::replace(buf, at..at, AudioBuffer::new(vec![0.0; samples]), "Inserir silêncio"))
}

/// Linear fade from gain 0 at the first sample to gain 1 at the last.
pub fn fade_in(buf: &AudioBuffer, r: Range<usize>) -> Result<Splice, EditError> {
    need(&r)?;
    let d = (r.len().max(2) - 1) as f32;
    Ok(transform(buf, r, "Fade de entrada", |i, x| x * (i as f32 / d)))
}

/// Linear fade from gain 1 at the first sample to gain 0 at the last.
pub fn fade_out(buf: &AudioBuffer, r: Range<usize>) -> Result<Splice, EditError> {
    need(&r)?;
    let d = (r.len().max(2) - 1) as f32;
    Ok(transform(buf, r, "Fade de saída", |i, x| x * (1.0 - i as f32 / d)))
}

pub fn gain(buf: &AudioBuffer, r: Range<usize>, db: f32) -> Result<Splice, EditError> {
    need(&r)?;
    let g = 10f32.powf(db / 20.0);
    Ok(transform(buf, r, "Ganho", |_, x| (x * g).clamp(-1.0, 1.0)))
}

/// Scale so the peak of `r` hits `target_db` dBFS. Silence is left unchanged.
pub fn normalize(buf: &AudioBuffer, r: Range<usize>, target_db: f32) -> Result<Splice, EditError> {
    need(&r)?;
    let peak = buf[r.clone()].iter().fold(0.0f32, |m, x| m.max(x.abs()));
    let g = if peak > 1e-9 { 10f32.powf(target_db / 20.0) / peak } else { 1.0 };
    Ok(transform(buf, r, "Normalizar", |_, x| x * g))
}

/// Replace `r` with `new`, which may be shorter or longer (voice tools: pauses shortened, speed
/// changed) or the same length (pitch, mouth-noise repair).
pub fn replace_region(
    buf: &AudioBuffer,
    r: Range<usize>,
    new: AudioBuffer,
    label: &'static str,
) -> Result<Splice, EditError> {
    need(&r)?;
    if buf.len() - r.len() + new.len() > MAX_TAKE_SAMPLES {
        return Err(EditError::TooLong);
    }
    Ok(Splice::replace(buf, r, new, label))
}

/// Replace `r` with `v + keep · (x − v)` where `voice` is the isolated voice of `r`.
pub fn apply_isolation(buf: &AudioBuffer, r: Range<usize>, voice: &[f32], keep_background: f32) -> Splice {
    assert_eq!(voice.len(), r.len());
    let k = keep_background.clamp(0.0, 1.0);
    transform(buf, r, "Isolar voz", |i, x| voice[i] + k * (x - voice[i]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(v: &[f32]) -> AudioBuffer {
        AudioBuffer::new(v.to_vec())
    }

    fn after(buf: &AudioBuffer, s: &Splice) -> Vec<f32> {
        s.apply(buf).to_vec()
    }

    #[test]
    fn delete_and_trim() {
        let x = b(&[1., 2., 3., 4., 5.]);
        assert_eq!(after(&x, &delete(&x, 1..3).unwrap()), vec![1., 4., 5.]);
        assert_eq!(after(&x, &trim_to(&x, 1..3).unwrap()), vec![2., 3.]);
        assert_eq!(delete(&x, 2..2).unwrap_err(), EditError::NoSelection);
    }

    #[test]
    fn paste_inserts_or_replaces() {
        let x = b(&[1., 2., 3.]);
        let c = b(&[9., 9.]);
        assert_eq!(after(&x, &paste(&x, 1, 0..0, &c).unwrap()), vec![1., 9., 9., 2., 3.]);
        assert_eq!(after(&x, &paste(&x, 0, 0..2, &c).unwrap()), vec![9., 9., 3.]);
        assert_eq!(after(&x, &paste(&x, 3, 0..0, &c).unwrap()), vec![1., 2., 3., 9., 9.]);
        assert_eq!(paste(&x, 0, 0..0, &AudioBuffer::empty()).unwrap_err(), EditError::EmptyClipboard);
    }

    #[test]
    fn silence_length() {
        let x = b(&[1., 2.]);
        assert_eq!(after(&x, &insert_silence(&x, 1, 3).unwrap()), vec![1., 0., 0., 0., 2.]);
    }

    #[test]
    fn fades_hit_exact_endpoints() {
        let x = b(&[1.0; 11]);
        let fi = after(&x, &fade_in(&x, 0..11).unwrap());
        assert_eq!(fi[0], 0.0);
        assert_eq!(fi[10], 1.0);
        assert!((fi[5] - 0.5).abs() < 1e-6);
        let fo = after(&x, &fade_out(&x, 0..11).unwrap());
        assert_eq!(fo[0], 1.0);
        assert_eq!(fo[10], 0.0);
    }

    #[test]
    fn normalize_to_minus_one_db() {
        let x = b(&[0.1, -0.25, 0.2]);
        let y = after(&x, &normalize(&x, 0..3, -1.0).unwrap());
        let peak = y.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!((20.0 * peak.log10() + 1.0).abs() < 1e-5);
        // silence stays silence
        let z = b(&[0.0; 4]);
        assert_eq!(after(&z, &normalize(&z, 0..4, -1.0).unwrap()), vec![0.0; 4]);
    }

    #[test]
    fn gain_clamps() {
        let x = b(&[0.5, -0.9]);
        let y = after(&x, &gain(&x, 0..2, 12.0).unwrap());
        assert_eq!(y, vec![1.0, -1.0]);
        let y = after(&x, &gain(&x, 0..1, -6.0206).unwrap());
        assert!((y[0] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn splice_inverse_is_identity() {
        let x = b(&[1., 2., 3., 4.]);
        for s in [delete(&x, 1..2).unwrap(), paste(&x, 2, 0..0, &b(&[7.])).unwrap(), fade_in(&x, 0..4).unwrap()] {
            let y = s.apply(&x);
            assert_eq!(s.inverse().apply(&y).to_vec(), x.to_vec());
        }
    }

    #[test]
    fn replace_region_any_length() {
        let x = b(&[1., 2., 3., 4.]);
        assert_eq!(after(&x, &replace_region(&x, 1..3, b(&[9.]), "t").unwrap()), vec![1., 9., 4.]);
        assert_eq!(after(&x, &replace_region(&x, 1..3, b(&[7., 8., 9.]), "t").unwrap()), vec![1., 7., 8., 9., 4.]);
        assert_eq!(replace_region(&x, 2..2, b(&[1.]), "t").unwrap_err(), EditError::NoSelection);
    }

    #[test]
    fn replace_region_respects_the_take_limit() {
        let x = b(&[0.0; 4]);
        let huge = AudioBuffer::new(vec![0.0; MAX_TAKE_SAMPLES]);
        assert_eq!(replace_region(&x, 0..1, huge, "t").unwrap_err(), EditError::TooLong);
    }

    #[test]
    fn isolation_mix() {
        let x = b(&[1.0, 1.0]);
        let v = [0.25, 0.5];
        assert_eq!(after(&x, &apply_isolation(&x, 0..2, &v, 0.0)), vec![0.25, 0.5]);
        assert_eq!(after(&x, &apply_isolation(&x, 0..2, &v, 1.0)), vec![1.0, 1.0]);
        assert_eq!(after(&x, &apply_isolation(&x, 0..2, &v, 0.5)), vec![0.625, 0.75]);
    }
}
