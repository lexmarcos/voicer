//! Undo/redo with a byte budget.
//!
//! Accounting is conservative: each splice counts `(old + new) × 4` bytes even when its buffers
//! share an `Arc` with the take or with other entries, so real memory is never more than
//! `bytes()`. When a push exceeds the budget the oldest undo entries are evicted; a single
//! splice larger than the whole budget cannot be kept at all (the UI warns first, see
//! [`EditHistory::fits`]).

use std::collections::VecDeque;

use super::Splice;
use crate::limits::UNDO_BUDGET_BYTES;

pub struct EditHistory {
    undo: VecDeque<Splice>,
    redo: Vec<Splice>,
    bytes: usize,
    budget: usize,
}

impl Default for EditHistory {
    fn default() -> Self {
        Self::with_budget(UNDO_BUDGET_BYTES)
    }
}

impl EditHistory {
    pub fn with_budget(budget: usize) -> Self {
        EditHistory { undo: VecDeque::new(), redo: Vec::new(), bytes: 0, budget }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn budget(&self) -> usize {
        self.budget
    }

    /// Whether `s` can be kept in history at all.
    pub fn fits(&self, s: &Splice) -> bool {
        s.bytes() <= self.budget
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_label(&self) -> Option<&'static str> {
        self.undo.back().map(|s| s.label)
    }

    pub fn redo_label(&self) -> Option<&'static str> {
        self.redo.last().map(|s| s.label)
    }

    /// Record a splice that was just applied. Clears redo. Returns how many old entries were
    /// evicted to stay within budget.
    pub fn push(&mut self, s: Splice) -> usize {
        for r in self.redo.drain(..) {
            self.bytes -= r.bytes();
        }
        if !self.fits(&s) {
            self.clear();
            return 0;
        }
        self.bytes += s.bytes();
        self.undo.push_back(s);
        self.evict()
    }

    fn evict(&mut self) -> usize {
        let mut n = 0;
        while self.bytes > self.budget {
            match self.undo.pop_front() {
                Some(old) => {
                    self.bytes -= old.bytes();
                    n += 1;
                }
                None => break,
            }
        }
        n
    }

    /// Pop the last edit; the caller applies the returned inverse splice.
    pub fn undo(&mut self) -> Option<Splice> {
        let s = self.undo.pop_back()?;
        let inv = s.inverse();
        self.redo.push(s);
        Some(inv)
    }

    /// Pop the last undone edit; the caller applies the returned splice.
    pub fn redo(&mut self) -> Option<Splice> {
        let s = self.redo.pop()?;
        self.undo.push_back(s.clone());
        Some(s)
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioBuffer;
    use crate::edit::ops;
    use proptest::prelude::*;

    #[derive(Debug, Clone)]
    enum Op {
        Delete(usize, usize),
        Paste(usize, usize),
        Fade(usize, usize),
        Undo,
        Redo,
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0usize..400, 1usize..80).prop_map(|(a, l)| Op::Delete(a, l)),
            (0usize..400, 1usize..120).prop_map(|(a, l)| Op::Paste(a, l)),
            (0usize..400, 1usize..200).prop_map(|(a, l)| Op::Fade(a, l)),
            Just(Op::Undo),
            Just(Op::Redo),
        ]
    }

    proptest! {
        #[test]
        fn never_exceeds_budget_and_undo_restores(ops_list in prop::collection::vec(op(), 1..120), budget in 200usize..20_000) {
            let original = AudioBuffer::new((0..300).map(|i| i as f32 / 300.0).collect());
            let mut buf = original.clone();
            let mut h = EditHistory::with_budget(budget);
            let mut evicted = 0;
            for o in ops_list {
                let len = buf.len();
                let clamp = |a: usize, l: usize| { let a = a.min(len); a..(a + l).min(len) };
                let s = match o {
                    Op::Delete(a, l) => ops::delete(&buf, clamp(a, l)).ok(),
                    Op::Paste(a, l) => ops::paste(&buf, a.min(len), 0..0, &AudioBuffer::new(vec![0.5; l])).ok(),
                    Op::Fade(a, l) => ops::fade_in(&buf, clamp(a, l)).ok(),
                    Op::Undo => { if let Some(s) = h.undo() { buf = s.apply(&buf); } None }
                    Op::Redo => { if let Some(s) = h.redo() { buf = s.apply(&buf); } None }
                };
                if let Some(s) = s {
                    buf = s.apply(&buf);
                    if !h.fits(&s) { evicted += 1; }
                    evicted += h.push(s);
                }
                prop_assert!(h.bytes() <= h.budget());
            }
            while let Some(s) = h.undo() { buf = s.apply(&buf); }
            if evicted == 0 {
                prop_assert_eq!(buf.to_vec(), original.to_vec());
            }
        }
    }

    #[test]
    fn redo_invalidated_by_new_edit() {
        let x = AudioBuffer::new(vec![1.0; 10]);
        let mut h = EditHistory::default();
        let s = ops::delete(&x, 0..2).unwrap();
        let y = s.apply(&x);
        h.push(s);
        let inv = h.undo().unwrap();
        let x2 = inv.apply(&y);
        assert!(h.can_redo());
        h.push(ops::delete(&x2, 0..1).unwrap());
        assert!(!h.can_redo());
    }

    #[test]
    fn oversize_splice_clears_history() {
        let x = AudioBuffer::new(vec![1.0; 100]);
        let mut h = EditHistory::with_budget(100);
        h.push(ops::delete(&x, 0..5).unwrap());
        assert!(h.can_undo());
        let big = ops::fade_in(&x, 0..100).unwrap(); // 800 B
        assert!(!h.fits(&big));
        h.push(big);
        assert!(!h.can_undo());
        assert_eq!(h.bytes(), 0);
    }
}
