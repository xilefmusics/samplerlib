use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub struct RtQueue<const SLOTS: usize, const WORDS: usize> {
    slots: Box<[[AtomicU64; WORDS]]>,
    read: AtomicUsize,
    written: AtomicUsize,
}

impl<const SLOTS: usize, const WORDS: usize> Default for RtQueue<SLOTS, WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const SLOTS: usize, const WORDS: usize> RtQueue<SLOTS, WORDS> {
    pub fn new() -> Self {
        Self {
            slots: (0..SLOTS)
                .map(|_| std::array::from_fn(|_| AtomicU64::new(0)))
                .collect(),
            read: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
        }
    }

    pub fn is_full(&self) -> bool {
        self.len() == SLOTS
    }

    pub fn len(&self) -> usize {
        let read = self.read.load(Ordering::Acquire);
        self.written.load(Ordering::Acquire).wrapping_sub(read)
    }

    pub fn push(&self, words: [u64; WORDS]) -> bool {
        if self.is_full() {
            return false;
        }
        let written = self.written.load(Ordering::Relaxed);
        for (slot, word) in self.slots[written % SLOTS].iter().zip(words) {
            slot.store(word, Ordering::Relaxed);
        }
        self.written
            .store(written.wrapping_add(1), Ordering::Release);
        true
    }

    pub fn pop(&self) -> Option<[u64; WORDS]> {
        self.pop_if(|_| true)
    }

    pub fn pop_if(&self, ready: impl FnOnce(u64) -> bool) -> Option<[u64; WORDS]> {
        let read = self.read.load(Ordering::Relaxed);
        if read == self.written.load(Ordering::Acquire) {
            return None;
        }
        let slot = &self.slots[read % SLOTS];
        if !ready(slot[0].load(Ordering::Relaxed)) {
            return None;
        }
        let words = std::array::from_fn(|index| slot[index].load(Ordering::Relaxed));
        self.read.store(read.wrapping_add(1), Ordering::Release);
        Some(words)
    }
}
