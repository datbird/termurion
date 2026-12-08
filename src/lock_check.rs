//! A mutex for a lock that is held while it calls out. In debug and test builds a second take on
//! the thread that holds it panics with the lock's name instead of hanging, and so does a take
//! that breaks `lock_order::ORDER`. Release builds compile to a plain `std::sync::Mutex`.

use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::sync::{Condvar, LockResult, Mutex, MutexGuard, PoisonError, WaitTimeoutResult};
use std::time::Duration;

pub struct CheckedMutex<T: ?Sized> {
    #[cfg(any(debug_assertions, test))]
    name: &'static str,
    m: Mutex<T>,
}

impl<T> CheckedMutex<T> {
    /// `name` is one of `lock_order`'s constants.
    pub const fn new(name: &'static str, value: T) -> CheckedMutex<T> {
        #[cfg(not(any(debug_assertions, test)))]
        let _ = name;
        CheckedMutex {
            #[cfg(any(debug_assertions, test))]
            name,
            m: Mutex::new(value),
        }
    }
}

impl<T: ?Sized> CheckedMutex<T> {
    /// `Mutex::lock`, checked before it can block.
    pub fn lock(&self) -> LockResult<CheckedGuard<'_, T>> {
        #[cfg(any(debug_assertions, test))]
        held::take(self.key(), self.name);
        let wrap = |g| CheckedGuard {
            g: ManuallyDrop::new(g),
            #[cfg(any(debug_assertions, test))]
            key: self.key(),
        };
        match self.m.lock() {
            Ok(g) => Ok(wrap(g)),
            Err(e) => Err(PoisonError::new(wrap(e.into_inner()))),
        }
    }

    pub fn is_poisoned(&self) -> bool {
        self.m.is_poisoned()
    }

    #[cfg(any(debug_assertions, test))]
    fn key(&self) -> usize {
        (self as *const Self).cast::<u8>() as usize
    }
}

pub struct CheckedGuard<'a, T: ?Sized> {
    g: ManuallyDrop<MutexGuard<'a, T>>,
    #[cfg(any(debug_assertions, test))]
    key: usize,
}

impl<'a, T> CheckedGuard<'a, T> {
    /// `Condvar::wait`. The thread still counts as the holder while it waits: it can take nothing.
    pub fn wait(self, cv: &Condvar) -> LockResult<CheckedGuard<'a, T>> {
        let (g, rewrap) = self.into_parts();
        match cv.wait(g) {
            Ok(g) => Ok(rewrap(g)),
            Err(e) => Err(PoisonError::new(rewrap(e.into_inner()))),
        }
    }

    /// `Condvar::wait_timeout`.
    pub fn wait_timeout(self, cv: &Condvar, d: Duration) -> LockResult<(CheckedGuard<'a, T>, WaitTimeoutResult)> {
        let (g, rewrap) = self.into_parts();
        match cv.wait_timeout(g, d) {
            Ok((g, t)) => Ok((rewrap(g), t)),
            Err(e) => {
                let (g, t) = e.into_inner();
                Err(PoisonError::new((rewrap(g), t)))
            }
        }
    }

    /// The std guard, and how to wrap it again, with the held record kept.
    #[allow(clippy::type_complexity)]
    fn into_parts(self) -> (MutexGuard<'a, T>, impl FnOnce(MutexGuard<'a, T>) -> CheckedGuard<'a, T>) {
        let mut me = ManuallyDrop::new(self);
        // SAFETY: `me` is never dropped, so the guard is moved out exactly once.
        let g = unsafe { ManuallyDrop::take(&mut me.g) };
        #[cfg(any(debug_assertions, test))]
        let key = me.key;
        let rewrap = move |g| CheckedGuard {
            g: ManuallyDrop::new(g),
            #[cfg(any(debug_assertions, test))]
            key,
        };
        (g, rewrap)
    }
}

impl<T: ?Sized> Drop for CheckedGuard<'_, T> {
    fn drop(&mut self) {
        // SAFETY: dropped once, here; `into_parts` skips this drop.
        unsafe { ManuallyDrop::drop(&mut self.g) };
        #[cfg(any(debug_assertions, test))]
        held::give(self.key);
    }
}

impl<T: ?Sized> Deref for CheckedGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.g
    }
}

impl<T: ?Sized> DerefMut for CheckedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.g
    }
}

#[cfg(any(debug_assertions, test))]
mod held {
    use std::cell::RefCell;

    thread_local! {
        static HELD: RefCell<Vec<(usize, &'static str)>> = const { RefCell::new(Vec::new()) };
    }

    fn rank(name: &str) -> Option<usize> {
        crate::lock_order::ORDER.iter().position(|n| *n == name)
    }

    pub fn take(key: usize, name: &'static str) {
        HELD.with(|h| {
            let mut h = h.borrow_mut();
            if h.iter().any(|(k, _)| *k == key) {
                drop(h);
                panic!("the lock {name} is taken twice on one thread: drop the first guard before taking the second");
            }
            if h.iter().any(|(_, n)| *n == name) {
                drop(h);
                panic!("the lock {name} is taken while another {name} is held: two of one kind never nest");
            }
            let after = h.iter().find(|(_, n)| rank(n).zip(rank(name)).is_some_and(|(a, b)| a > b)).map(|(_, n)| *n);
            if let Some(outer) = after {
                drop(h);
                panic!("the lock {name} is taken while {outer} is held, against lock_order::ORDER");
            }
            h.push((key, name));
        });
    }

    pub fn give(key: usize) {
        // The thread-local may be gone already when a guard drops at thread exit.
        let _ = HELD.try_with(|h| {
            let mut h = h.borrow_mut();
            if let Some(i) = h.iter().rposition(|(k, _)| *k == key) {
                h.swap_remove(i);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "the lock api_server mail is taken twice on one thread")]
    fn a_second_take_on_one_thread_panics() {
        let m = CheckedMutex::new(crate::lock_order::API_MAIL, 0);
        let _a = m.lock().unwrap();
        let _b = m.lock().unwrap();
    }

    #[test]
    #[should_panic(expected = "the lock host_client slot is taken while api_server mail is held")]
    fn a_take_against_the_order_panics() {
        let mail = CheckedMutex::new(crate::lock_order::API_MAIL, ());
        let slot = CheckedMutex::new(crate::lock_order::HOST_SLOT, ());
        let _m = mail.lock().unwrap();
        let _s = slot.lock().unwrap();
    }

    #[test]
    #[should_panic(expected = "the lock host_client slot is taken while another host_client slot is held")]
    fn two_locks_of_one_kind_never_nest() {
        let a = CheckedMutex::new(crate::lock_order::HOST_SLOT, ());
        let b = CheckedMutex::new(crate::lock_order::HOST_SLOT, ());
        let _a = a.lock().unwrap();
        let _b = b.lock().unwrap();
    }

    #[test]
    fn takes_in_order_and_after_a_drop_are_fine() {
        let slot = CheckedMutex::new(crate::lock_order::HOST_SLOT, 1);
        let budget = CheckedMutex::new(crate::lock_order::PTY_BUDGET, 2);
        {
            let a = slot.lock().unwrap();
            let b = budget.lock().unwrap();
            assert_eq!(*a + *b, 3);
        }
        let _again = budget.lock().unwrap();
        // Another thread waits instead of panicking.
        let shared = std::sync::Arc::new(CheckedMutex::new(crate::lock_order::API_MAIL, 0));
        let s2 = shared.clone();
        drop(_again);
        let g = shared.lock().unwrap();
        let t = std::thread::spawn(move || *s2.lock().unwrap() += 1);
        std::thread::sleep(Duration::from_millis(20));
        drop(g);
        t.join().unwrap();
        assert_eq!(*shared.lock().unwrap(), 1);
    }

    #[test]
    fn a_wait_keeps_the_guard_and_gives_it_back() {
        let m = std::sync::Arc::new((CheckedMutex::new(crate::lock_order::PTY_BUDGET, false), Condvar::new()));
        let m2 = m.clone();
        let t = std::thread::spawn(move || {
            *m2.0.lock().unwrap() = true;
            m2.1.notify_all();
        });
        let mut g = m.0.lock().unwrap();
        while !*g {
            g = g.wait_timeout(&m.1, Duration::from_millis(50)).unwrap().0;
        }
        drop(g);
        t.join().unwrap();
        // The record went with the guard: a fresh take is fine.
        drop(m.0.lock().unwrap());
    }

    #[test]
    fn a_poisoned_lock_is_read_through() {
        let m = std::sync::Arc::new(CheckedMutex::new(crate::lock_order::AI_KEYS, 5));
        let m2 = m.clone();
        let _ = std::thread::spawn(move || {
            let _g = m2.lock().unwrap();
            panic!("poison it");
        })
        .join();
        assert_eq!(*m.lock().unwrap_or_else(|e| e.into_inner()), 5);
    }

    /// Every name a checked lock is made with is in the order, so the order check sees it.
    #[test]
    fn every_checked_lock_is_named_in_the_order() {
        let mut bad = Vec::new();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let order = std::fs::read_to_string(root.join("lock_order.rs")).unwrap();
        let list = order.split("pub const ORDER").nth(1).unwrap();
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                if p.extension().is_none_or(|x| x != "rs") || p.ends_with("lock_check.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                for (n, line) in text.lines().enumerate() {
                    for (k, _) in line.match_indices("CheckedMutex::new(") {
                        let name = line[k + "CheckedMutex::new(".len()..].split([',', ')']).next().unwrap_or("").trim();
                        let short = name.strip_prefix("crate::lock_order::").unwrap_or("");
                        let named = !short.is_empty() && order.contains(&format!("pub const {short}: &str")) && list.contains(&format!("    {short},\n"));
                        if !named {
                            bad.push(format!("{}:{}: {name}", p.display(), n + 1));
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "a checked lock is named by a lock_order constant:\n{}", bad.join("\n"));
    }
}
