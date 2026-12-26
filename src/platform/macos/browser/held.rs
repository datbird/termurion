//! Held WebKit completion handlers: every stored decision is answered at most once, either by the
//! caller or with its refusal when the view drops.

use std::collections::HashMap;

struct Entry<T> {
    value: T,
    refuse: Box<dyn FnOnce(T)>,
}

/// Table of pending WebKit decision/completion handlers keyed by monotonic `u64` token.
pub struct Held<T> {
    next: u64,
    entries: HashMap<u64, Entry<T>>,
}

impl<T> Default for Held<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Held<T> {
    pub fn new() -> Self {
        Self {
            next: 0,
            entries: HashMap::new(),
        }
    }

    /// Stores `value` alongside its `on_refuse` fallback and returns its unique token.
    pub fn insert(&mut self, value: T, on_refuse: impl FnOnce(T) + 'static) -> u64 {
        self.next = self.next.wrapping_add(1).max(1);
        let token = self.next;
        self.entries.insert(
            token,
            Entry {
                value,
                refuse: Box::new(on_refuse),
            },
        );
        token
    }

    /// Removes and passes the stored value to `act`, returning false if already answered/refused.
    pub fn answer(&mut self, token: u64, act: impl FnOnce(T)) -> bool {
        if let Some(entry) = self.entries.remove(&token) {
            act(entry.value);
            true
        } else {
            false
        }
    }

    /// Removes and returns all pending entries as `(value, on_refuse)` pairs so callers can run
    /// their refusals outside any `RefCell` borrow.
    pub fn drain_refusals(&mut self) -> Vec<Box<dyn FnOnce()>>
    where
        T: 'static,
    {
        self.entries
            .drain()
            .map(|(_, entry)| -> Box<dyn FnOnce()> {
                let value = entry.value;
                let refuse = entry.refuse;
                Box::new(move || refuse(value))
            })
            .collect()
    }

    pub fn get(&self, token: u64) -> Option<&T> {
        self.entries.get(&token).map(|e| &e.value)
    }

    pub fn get_mut(&mut self, token: u64) -> Option<&mut T> {
        self.entries.get_mut(&token).map(|e| &mut e.value)
    }

    pub fn contains(&self, token: u64) -> bool {
        self.entries.contains_key(&token)
    }

    pub fn find_mut(&mut self, mut pred: impl FnMut(&mut T) -> bool) -> Option<u64> {
        for (&tok, entry) in &mut self.entries {
            if pred(&mut entry.value) {
                return Some(tok);
            }
        }
        None
    }

    /// Removes and returns refusal closures for every entry matching `pred`.
    pub fn drain_if(&mut self, mut pred: impl FnMut(&T) -> bool) -> Vec<Box<dyn FnOnce()>>
    where
        T: 'static,
    {
        let tokens: Vec<u64> = self
            .entries
            .iter()
            .filter_map(|(&tok, entry)| pred(&entry.value).then_some(tok))
            .collect();
        let mut out = Vec::with_capacity(tokens.len());
        for tok in tokens {
            if let Some(entry) = self.entries.remove(&tok) {
                let value = entry.value;
                let refuse = entry.refuse;
                out.push(Box::new(move || refuse(value)) as Box<dyn FnOnce()>);
            }
        }
        out
    }

    /// Refuses and removes every remaining entry in place.
    pub fn refuse_all(&mut self) {
        for (_, entry) in self.entries.drain() {
            (entry.refuse)(entry.value);
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl<T> Drop for Held<T> {
    fn drop(&mut self) {
        self.refuse_all();
    }
}
