//! Non-destructive-feeling editing over immutable buffers.
//!
//! Every edit is a [`Splice`]: "replace `old` at `start` with `new`". Applying a splice builds a
//! fresh [`AudioBuffer`]; undo applies the inverse splice. Ops in [`ops`] are pure functions that
//! compute the splice for the current buffer.

pub mod history;
pub mod ops;

use std::ops::Range;

use crate::audio::AudioBuffer;

#[derive(Clone, Debug)]
pub struct Splice {
    pub start: usize,
    pub old: AudioBuffer,
    pub new: AudioBuffer,
    pub label: &'static str,
}

impl Splice {
    pub fn replace(buf: &AudioBuffer, range: Range<usize>, new: AudioBuffer, label: &'static str) -> Splice {
        Splice { start: range.start, old: buf.slice(range), new, label }
    }

    /// Apply to `buf`. Panics if `buf` does not contain `old` at `start` (a history bug).
    pub fn apply(&self, buf: &AudioBuffer) -> AudioBuffer {
        let end = self.start + self.old.len();
        debug_assert!(end <= buf.len());
        let n = buf.len() - self.old.len() + self.new.len();
        AudioBuffer::build(n, |out| {
            out[..self.start].copy_from_slice(&buf[..self.start]);
            out[self.start..self.start + self.new.len()].copy_from_slice(&self.new);
            out[self.start + self.new.len()..].copy_from_slice(&buf[end..]);
        })
    }

    pub fn inverse(&self) -> Splice {
        Splice { start: self.start, old: self.new.clone(), new: self.old.clone(), label: self.label }
    }

    /// Bytes this splice keeps alive in the history.
    pub fn bytes(&self) -> usize {
        self.old.bytes() + self.new.bytes()
    }

    /// Range the new content occupies after applying.
    pub fn new_range(&self) -> Range<usize> {
        self.start..self.start + self.new.len()
    }

    pub fn len_after(&self, before: usize) -> usize {
        before - self.old.len() + self.new.len()
    }
}
