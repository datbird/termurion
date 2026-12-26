//! The byte budget between a pty reader thread and whoever takes its chunks. The reader stops
//! reading once `PTY_BUDGET` bytes wait unread, so the program blocks on the full pty (or pipe)
//! instead of piling its output up in memory, and reads again at `PTY_RESUME` or less.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::lock_check::{CheckedGuard, CheckedMutex};
use std::time::Duration;

/// What this thread gave back (test only: the pool is shared by every test, so only the
/// giving thread can tell its own gives).
#[cfg(test)]
thread_local!(pub static GIVEN_HERE: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) });

/// A reader's chunk holds up to this many bytes.
pub const CHUNK: usize = 16 * 1024;
/// A pool keeps at most this many spare chunks.
const POOL_KEPT: usize = 64;

/// Spare chunk buffers, so a flood reuses its memory instead of allocating a chunk per read.
/// The reader takes one for each chunk and whoever consumes the chunk gives it back.
#[derive(Default)]
pub struct ChunkPool {
    spare: Mutex<Vec<Vec<u8>>>,
    made: AtomicUsize,
}

impl ChunkPool {
    /// An empty buffer with room for `CHUNK` bytes.
    pub fn take(&self) -> Vec<u8> {
        if let Some(v) = self.spare.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return v;
        }
        self.made.fetch_add(1, Ordering::Relaxed);
        Vec::with_capacity(CHUNK)
    }

    /// A buffer nobody needs any more. Only one of exactly `CHUNK` capacity is kept (a grown
    /// or decoded buffer is not a chunk), and no more than the cap. Where no local reader
    /// takes chunks (Windows) nothing is kept.
    pub fn give(&self, mut v: Vec<u8>) {
        if !cfg!(unix) || v.capacity() != CHUNK {
            return;
        }
        v.clear();
        #[cfg(test)]
        GIVEN_HERE.with(|g| g.borrow_mut().push(v.as_ptr() as usize));
        let mut spare = self.spare.lock().unwrap_or_else(|e| e.into_inner());
        if spare.len() < POOL_KEPT {
            spare.push(v);
        }
    }

    /// How many buffers this pool has allocated.
    pub fn made(&self) -> usize {
        self.made.load(Ordering::Relaxed)
    }
}

/// The pool the app's readers share.
pub fn chunks() -> &'static Arc<ChunkPool> {
    static POOL: std::sync::OnceLock<Arc<ChunkPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(Arc::default)
}

/// Gives a consumed chunk back to the readers' pool.
pub fn recycle(v: Vec<u8>) {
    chunks().give(v);
}

/// The reader stops reading at this many bytes queued.
pub const PTY_BUDGET: usize = 1 << 20;
/// It reads again at this many or less.
pub const PTY_RESUME: usize = 512 << 10;

pub struct Budget {
    /// Bytes queued and not yet taken, and closed (the pty is gone: never wait again).
    /// Held while `wait_for_room` asks `give_up`, so it is checked: `lock_order::PTY_BUDGET`.
    state: CheckedMutex<(usize, bool)>,
    room: Condvar,
}

impl Budget {
    pub fn new() -> Arc<Budget> {
        Arc::new(Budget { state: CheckedMutex::new(crate::lock_order::PTY_BUDGET, (0, false)), room: Condvar::new() })
    }

    fn lock(&self) -> CheckedGuard<'_, (usize, bool)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The reader queued `n` bytes.
    pub fn add(&self, n: usize) {
        self.lock().0 += n;
    }

    /// The consumer took `n` bytes. Wakes the reader only on the way down past `PTY_RESUME`: a
    /// reader waits only above it, so a take below it has nobody to wake (and a wake is a
    /// syscall per take during a flood).
    pub fn take(&self, n: usize) {
        let mut g = self.lock();
        let before = g.0;
        g.0 = g.0.saturating_sub(n);
        if before > PTY_RESUME && g.0 <= PTY_RESUME {
            self.room.notify_all();
        }
    }

    /// Returns at once below `PTY_BUDGET` or once closed. Otherwise waits until `PTY_RESUME` or
    /// less is queued, the budget closes, or `give_up` (asked every `every`) says so.
    pub fn wait_for_room(&self, every: Duration, mut give_up: impl FnMut() -> bool) {
        let mut g = self.lock();
        if g.0 < PTY_BUDGET {
            return;
        }
        while g.0 > PTY_RESUME && !g.1 {
            if give_up() {
                return;
            }
            g = g.wait_timeout(&self.room, every).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Wakes a waiting reader to ask `give_up` again now (a park request).
    pub fn poke(&self) {
        let _g = self.lock();
        self.room.notify_all();
    }

    pub fn queued(&self) -> usize {
        self.lock().0
    }

    /// The pty is going: no wait holds the reader any more, now or later.
    pub fn close(&self) {
        self.lock().1 = true;
        self.room.notify_all();
    }
}

/// A program that floods its pty forever, for the tests that fill the budget. On Windows cmd.exe
/// echoes a long line: under the full parallel suite each echo can take milliseconds, so a long
/// line fills the budget in a few hundred echoes.
#[cfg(test)]
pub(crate) fn test_flood() -> &'static str {
    static WIN: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| format!(r#"cmd.exe /d /c "for /l %i in (0,0,1) do @echo {}""#, "x".repeat(4000)));
    crate::platform::by_os(WIN.as_str(), "/bin/sh -c yes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    /// `wait_for_room` holds the budget while it asks `give_up`; a `give_up` that took it again
    /// panics with the lock's name in tests instead of hanging the reader.
    #[test]
    #[should_panic(expected = "the lock pty_budget state is taken twice on one thread")]
    fn the_budget_lock_is_checked() {
        let b = Budget::new();
        b.add(PTY_BUDGET);
        b.wait_for_room(Duration::from_millis(1), || b.queued() == 0);
    }

    const CHUNK: usize = 64 * 1024;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A reader that adds a chunk per turn after `wait_for_room`, counting its turns.
    fn reader(b: Arc<Budget>, turns: Arc<std::sync::atomic::AtomicUsize>, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                b.wait_for_room(ms(100), || false);
                if stop.load(Ordering::Acquire) {
                    break;
                }
                b.add(CHUNK);
                turns.fetch_add(1, Ordering::AcqRel);
            }
        })
    }

    /// Waits until `turns` stops moving for 100 ms; returns its value.
    fn settled(turns: &std::sync::atomic::AtomicUsize) -> usize {
        let mut last = turns.load(Ordering::Acquire);
        loop {
            std::thread::sleep(ms(100));
            let now = turns.load(Ordering::Acquire);
            if now == last {
                return now;
            }
            last = now;
        }
    }

    #[test]
    fn the_reader_waits_at_the_budget_and_resumes_at_half() {
        let b = Budget::new();
        let turns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let t = reader(b.clone(), turns.clone(), stop.clone());
        let at = settled(&turns);
        assert!(b.queued() >= PTY_BUDGET, "it read up to the budget: {}", b.queued());
        assert_eq!(b.queued(), PTY_BUDGET, "and stopped there");
        b.take(b.queued() - (PTY_RESUME + 1));
        std::thread::sleep(ms(100));
        assert_eq!(turns.load(Ordering::Acquire), at, "still waiting one byte above the resume mark");
        b.take(1);
        let end = Instant::now() + ms(100);
        while turns.load(Ordering::Acquire) == at {
            assert!(Instant::now() < end, "it read again within 100 ms of the resume mark");
            std::thread::sleep(ms(2));
        }
        stop.store(true, Ordering::Release);
        b.close();
        t.join().unwrap();
    }

    #[test]
    fn a_take_past_the_resume_mark_wakes_the_reader() {
        let b = Budget::new();
        b.add(2 * PTY_BUDGET);
        let b2 = b.clone();
        // A long `every`: only the take's wake can end the wait in time.
        let t = std::thread::spawn(move || b2.wait_for_room(Duration::from_secs(60), || false));
        std::thread::sleep(ms(100));
        b.take(PTY_BUDGET);
        std::thread::sleep(ms(100));
        assert!(!t.is_finished(), "still above the resume mark");
        let at = Instant::now();
        b.take(PTY_BUDGET);
        t.join().unwrap();
        assert!(at.elapsed() < ms(100), "one take from above the mark to 0 wakes it: {:?}", at.elapsed());
        assert_eq!(b.queued(), 0);
    }

    #[test]
    fn close_ends_a_wait_for_good() {
        let b = Budget::new();
        b.add(PTY_BUDGET);
        let b2 = b.clone();
        let t = std::thread::spawn(move || b2.wait_for_room(ms(100), || false));
        std::thread::sleep(ms(100));
        assert!(!t.is_finished(), "it waits at the budget");
        let closed = Instant::now();
        b.close();
        t.join().unwrap();
        assert!(closed.elapsed() < ms(100), "close ends the wait at once: {:?}", closed.elapsed());
        b.add(10 * PTY_BUDGET);
        let at = Instant::now();
        b.wait_for_room(ms(100), || false);
        assert!(at.elapsed() < ms(50), "a closed budget never waits");
    }

    #[test]
    fn give_up_ends_a_wait() {
        let b = Budget::new();
        b.add(PTY_BUDGET);
        let start = Instant::now();
        b.wait_for_room(ms(10), || start.elapsed() >= ms(50));
        let took = start.elapsed();
        assert!(took >= ms(50) && took < ms(100), "{took:?}");
    }

    #[test]
    fn take_never_goes_below_zero() {
        let b = Budget::new();
        b.add(10);
        b.take(25);
        assert_eq!(b.queued(), 0);
        b.add(5);
        assert_eq!(b.queued(), 5);
    }
}
