//! When to wake for the next frame of a kitty graphics animation, and which animated images a
//! frame draws (iTerm2's iTermAnimationRefreshScheduler).

use std::time::{Duration, Instant};

use crate::scene::Frame;

/// Set in the texture id of an animated image: a renderer keeps only its newest picture.
pub const ANIMATED_IMAGE_TAG: u64 = 1 << 62;

/// The most a wake-up may come after its frame is due.
const MAX_LEEWAY: Duration = Duration::from_secs(1);

/// Seconds on a clock that never goes back, for animation frame times.
pub fn now() -> f64 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

/// The texture ids of the animated images `frame` draws, into `out` (sorted). Taken from the finished
/// frame, so an image that is scrolled away or cut by something over it is not there.
pub fn drawn_in(frame: &Frame, out: &mut Vec<u64>) {
    for q in frame.images_below.iter().chain(&frame.images).chain(&frame.images_over) {
        let id = q.key.0;
        if id & (ANIMATED_IMAGE_TAG | crate::platform::browser::STREAM_IMAGE_TAG) == ANIMATED_IMAGE_TAG {
            out.push(id);
        }
    }
    out.sort_unstable();
    out.dedup();
}

/// Pixel bytes animation commands process in one hold of a screen's lock, blended ones counted
/// `BLEND_WEIGHT` times: about 10 ms in a release build. One command may pass it by its own cost.
pub const HOLD_WORK: usize = 32 << 20;

/// What a blended byte counts for against a copied one.
pub const BLEND_WEIGHT: usize = 4;

/// The most a screen's animation commands may process at once, and what comes back each second:
/// past it they are answered with no room, so output cannot ask for work without end.
pub const ALLOWANCE: u64 = 4 << 30;
pub const ALLOWANCE_REFILL: f64 = (256u64 << 20) as f64;

/// What animation commands processed, and may still.
#[derive(Debug)]
pub struct WorkMeter {
    /// Every byte so far.
    pub total: u64,
    hold: usize,
    pub allowance: u64,
    /// Bytes a second.
    pub refill: f64,
    at: f64,
}

impl Default for WorkMeter {
    fn default() -> Self {
        Self { total: 0, hold: 0, allowance: ALLOWANCE, refill: ALLOWANCE_REFILL, at: now() }
    }
}

impl WorkMeter {
    /// The lock was taken anew.
    pub fn start_hold(&mut self) {
        self.hold = 0;
    }

    /// What this hold may still process.
    pub fn left(&self) -> usize {
        HOLD_WORK.saturating_sub(self.hold)
    }

    pub fn spend(&mut self, bytes: usize) {
        self.total += bytes as u64;
        self.hold = self.hold.saturating_add(bytes);
        self.allowance = self.allowance.saturating_sub(bytes as u64);
    }

    /// Whether another command may process pixels at `now`.
    pub fn allows(&mut self, now: f64) -> bool {
        let back = ((now - self.at).max(0.0) * self.refill) as u64;
        if back > 0 {
            self.allowance = self.allowance.saturating_add(back).min(ALLOWANCE);
            self.at = now;
        }
        self.allowance > 0
    }
}

/// Set when a screen keeps output for later, so the app comes back to it.
static BACKLOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn note_backlog() {
    BACKLOG.store(true, std::sync::atomic::Ordering::Release);
}

pub fn take_backlog() -> bool {
    BACKLOG.swap(false, std::sync::atomic::Ordering::AcqRel)
}

/// When to look at the animations again: never sooner than one draw period, whatever their gaps.
pub fn next_wake(sched: &mut Scheduler, now: Instant, wait: Option<Duration>, period: Duration) -> Option<Instant> {
    let soonest = now + period;
    if sched.should_stay_active(wait, period, true) {
        return Some(soonest);
    }
    sched.wake_at().map(|t| t.max(soonest))
}

/// Whether any of these pictures is an animated image's.
pub fn any_animated(lists: [&[crate::scene::ImageQuad]; 3]) -> bool {
    lists.iter().copied().flatten().any(|q| q.key.0 & (ANIMATED_IMAGE_TAG | crate::platform::browser::STREAM_IMAGE_TAG) == ANIMATED_IMAGE_TAG)
}

/// Holds the one wake-up for a frame that is due later.
pub struct Scheduler {
    clock: Box<dyn Fn() -> Instant>,
    wake: Option<Instant>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::with_clock(Instant::now)
    }
}

impl Scheduler {
    pub fn with_clock(clock: impl Fn() -> Instant + 'static) -> Self {
        Self { clock: Box::new(clock), wake: None }
    }

    /// When the scheduled wake-up is due.
    pub fn wake_at(&self) -> Option<Instant> {
        self.wake
    }

    /// Whether the next frame is due within one active period. Otherwise, when `can_schedule`,
    /// makes sure one wake-up comes for it: never early, and late by at most 10% of the wait.
    pub fn should_stay_active(&mut self, until_next: Option<Duration>, active_period: Duration, can_schedule: bool) -> bool {
        let Some(wait) = until_next else {
            self.wake = None;
            return false;
        };
        if wait <= active_period {
            return true;
        }
        if !can_schedule {
            return false;
        }
        let now = (self.clock)();
        // A gap is at most i32::MAX milliseconds.
        let due = now + wait;
        let leeway = (wait / 10).min(MAX_LEEWAY);
        if self.wake.is_none_or(|w| w <= now || w > due + leeway) {
            self.wake = Some(due);
        }
        false
    }

    pub fn wake_fired(&mut self) {
        self.wake = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Screen;
    use std::cell::Cell;
    use std::rc::Rc;

    const PERIOD: Duration = Duration::from_millis(16);

    /// A scheduler and the milliseconds its clock reads past the start.
    fn scheduler() -> (Scheduler, Instant, Rc<Cell<u64>>) {
        let start = Instant::now();
        let at = Rc::new(Cell::new(0));
        let clock = at.clone();
        (Scheduler::with_clock(move || start + Duration::from_millis(clock.get())), start, at)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn far_frame_schedules_one_wake() {
        let (mut s, start, at) = scheduler();
        assert!(!s.should_stay_active(Some(ms(2000)), PERIOD, true));
        assert_eq!(s.wake_at(), Some(start + ms(2000)));
        // Passes in between ask again, a little later each time: the wake stays.
        at.set(500);
        assert!(!s.should_stay_active(Some(ms(1500)), PERIOD, true));
        assert_eq!(s.wake_at(), Some(start + ms(2000)));
        // A wake within the leeway of a sooner frame stays; a much sooner frame moves it.
        assert!(!s.should_stay_active(Some(ms(1400)), PERIOD, true));
        assert_eq!(s.wake_at(), Some(start + ms(2000)), "10% leeway");
        assert!(!s.should_stay_active(Some(ms(500)), PERIOD, true));
        assert_eq!(s.wake_at(), Some(start + ms(1000)));
        // Never early: a later frame replaces a wake that would come before it.
        s.wake_fired();
        assert_eq!(s.wake_at(), None);
        assert!(!s.should_stay_active(Some(ms(3000)), PERIOD, true));
        assert_eq!(s.wake_at(), Some(start + ms(3500)));
        // The leeway is at most a second.
        s.wake_fired();
        assert!(!s.should_stay_active(Some(ms(100_000)), PERIOD, true));
        assert!(!s.should_stay_active(Some(ms(98_900)), PERIOD, true));
        assert_eq!(s.wake_at(), Some(start + ms(99_400)));
        // Nothing is scheduled when it is not allowed, or when no frame is due.
        s.wake_fired();
        assert!(!s.should_stay_active(Some(ms(2000)), PERIOD, false));
        assert_eq!(s.wake_at(), None);
        assert!(!s.should_stay_active(None, PERIOD, true));
        assert_eq!(s.wake_at(), None);
    }

    #[test]
    fn only_an_animated_images_newest_texture_is_kept() {
        let id = ANIMATED_IMAGE_TAG | 7;
        assert!(crate::draw_list::stale_picture((id, 1), (id, 2)));
        assert!(!crate::draw_list::stale_picture((id, 2), (id, 2)));
        assert!(!crate::draw_list::stale_picture((ANIMATED_IMAGE_TAG | 8, 1), (id, 2)));
        assert!(!crate::draw_list::stale_picture((7, 0), (7, 1)), "a GIF keeps its frames");
    }

    #[test]
    fn near_frame_keeps_the_active_cadence() {
        let (mut s, start, _) = scheduler();
        assert!(s.should_stay_active(Some(ms(16)), PERIOD, true));
        assert!(s.should_stay_active(Some(ms(0)), PERIOD, false));
        assert_eq!(s.wake_at(), None);
        assert!(!s.should_stay_active(Some(ms(17)), PERIOD, true));
        assert_eq!(s.wake_at(), Some(start + ms(17)));
    }

    fn send(s: &mut Screen, keys: &str, data: &[u8]) {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(data);
        s.feed(format!("\x1b_G{keys},q=2;{data}\x1b\\").as_bytes());
    }

    /// A screen with a 10x20 white image and a second frame with this gap.
    fn animated(gap: i64) -> Screen {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        send(&mut s, "a=T,i=1,f=32,s=10,v=20,C=1", &[255; 800]);
        send(&mut s, &format!("a=f,i=1,f=32,s=10,v=20,z={gap}"), &[9; 800]);
        s
    }

    fn drawn(s: &mut Screen) -> Vec<u64> {
        let mut frame = Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        crate::scene::draw_pane(&mut frame, s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        let mut out = Vec::new();
        drawn_in(&frame, &mut out);
        out
    }

    #[test]
    fn gapless_loop_never_runs_the_active_cadence() {
        let mut s = animated(-1);
        send(&mut s, "a=a,i=1,s=3", b"");
        let ids = drawn(&mut s);
        assert_eq!(ids.len(), 1);
        let (changed, next) = s.advance_kitty_animations(&ids, now() + 10.0);
        assert!(!changed);
        assert_eq!(next, None, "every gap is 0: nothing is ever due");
    }

    #[test]
    fn no_wake_comes_sooner_than_the_draw_interval() {
        // A 1 ms root and one gapless frame: the animation goes round to the frame it shows.
        let mut s = animated(-1);
        send(&mut s, "a=a,i=1,r=1,z=1,s=3", b"");
        let ids = drawn(&mut s);
        let (mut sched, start, at) = scheduler();
        let t = now();
        let mut ms_now = 0;
        for _ in 0..100 {
            let clock = t + ms_now as f64 / 1000.0;
            let (_, due) = s.advance_kitty_animations(&ids, clock);
            let wait = due.map(|d| Duration::from_secs_f64((d - clock).max(0.0)));
            at.set(ms_now);
            let wake = next_wake(&mut sched, start + ms(ms_now), wait, PERIOD).expect("it goes on");
            let gap = wake - (start + ms(ms_now));
            assert!(gap >= PERIOD, "{gap:?}");
            ms_now += gap.as_millis() as u64;
        }
        // Also a wake already set that is nearly due.
        sched.wake_fired();
        at.set(0);
        assert!(!sched.should_stay_active(Some(ms(20)), PERIOD, true));
        assert!(next_wake(&mut sched, start + ms(19), Some(ms(40)), PERIOD).unwrap() >= start + ms(35));
    }

    #[test]
    fn hidden_animation_schedules_no_refresh() {
        let mut s = animated(40);
        send(&mut s, "a=a,i=1,s=3", b"");
        assert_eq!(s.advance_kitty_animations(&[], now() + 10.0), (false, None), "a hidden tab draws nothing");
        // Scrolled out of view.
        s.feed("\r\n".repeat(20).as_bytes());
        let ids = drawn(&mut s);
        assert!(ids.is_empty());
        assert_eq!(s.advance_kitty_animations(&ids, now() + 10.0), (false, None));
        // Covered by a floating pane.
        let mut s = animated(40);
        let mut frame = Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        crate::scene::draw_pane(&mut frame, &mut s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        send(&mut s, "a=a,i=1,c=2", b"");
        crate::scene::lay_float_over(&mut frame, Frame::default(), rect, 20.0, 1.0);
        let mut ids = Vec::new();
        drawn_in(&frame, &mut ids);
        assert!(ids.is_empty());
    }

    #[test]
    fn animation_resumes_at_the_right_frame_when_shown() {
        let mut s = animated(1000);
        send(&mut s, "a=f,i=1,f=32,s=10,v=20,z=1000", &[5; 800]);
        send(&mut s, "a=a,i=1,r=1,z=1000,s=3", b"");
        let ids = drawn(&mut s);
        let t = now();
        assert!(s.advance_kitty_animations(&ids, t + 1.5).0);
        s.refresh_kitty_pictures();
        assert_eq!(s.kitty.images[&1].2[0], 9);
        // Hidden for a long time, then shown: it goes on from the frame it left, to the next.
        assert_eq!(s.advance_kitty_animations(&[], t + 100.0), (false, None));
        assert_eq!(s.kitty.images[&1].2[0], 9);
        let ids = drawn(&mut s);
        let (changed, next) = s.advance_kitty_animations(&ids, t + 100.0);
        assert!(changed);
        s.refresh_kitty_pictures();
        assert_eq!(s.kitty.images[&1].2[0], 5);
        assert!(next.is_some_and(|n| (n - (t + 101.0)).abs() < 1e-6), "{next:?}");
    }
}
