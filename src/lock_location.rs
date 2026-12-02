//! Window > Lock Location (iTerm2 96b53e37c cfa49e72c). Pure rules: what a lock remembers, when it
//! goes dormant, what it learns and what it puts back. The window calls and the monitor list are
//! the app's (`app::windows_ui`) and `platform::window_place`.
//!
//! The anchor is a display, that display's size when the lock was taken, and the window's frame
//! relative to the display's origin. A display is told from the others by its key and, for
//! twins that share a key, by its place in left to right order. Everything is physical pixels.
//!
//! A lock must also know when not to learn. A resize cannot be told from a move by looking at it
//! (a font change, a split, tmux and the API all resize a window), but the time can: the lock goes
//! dormant the moment the displays change and learns nothing until the window has verifiably been
//! put back where it belongs.

use toml::{Table, Value};

/// A frame or a display's area, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    fn origin(&self) -> (i32, i32) {
        (self.x, self.y)
    }

    /// Whether the middle of `r` is inside this rect.
    fn holds_center_of(&self, r: Rect) -> bool {
        let (cx, cy) = (r.x as i64 + r.w as i64 / 2, r.y as i64 + r.h as i64 / 2);
        cx >= self.x as i64 && cx < self.x as i64 + self.w as i64 && cy >= self.y as i64 && cy < self.y as i64 + self.h as i64
    }

    fn overlap(&self, r: Rect) -> i64 {
        let w = (self.x as i64 + self.w as i64).min(r.x as i64 + r.w as i64) - (self.x as i64).max(r.x as i64);
        let h = (self.y as i64 + self.h as i64).min(r.y as i64 + r.h as i64) - (self.y as i64).max(r.y as i64);
        if w > 0 && h > 0 { w * h } else { 0 }
    }
}

/// A monitor as the app reads it: a key that names the model, and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Display {
    pub key: String,
    pub rect: Rect,
}

/// Which display, as far as one can tell. Many monitors report no serial number, so two of one
/// model share a key; `ordinal` is the place among those twins left to right and `count` how
/// many there were. Any change in the count means the twins can no longer be told apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayId {
    pub key: String,
    pub ordinal: usize,
    pub count: usize,
}

/// What a frame event asks of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Put the window at this frame.
    Restore(Rect),
    /// The lock took the new size and place as the one to keep.
    Learn,
    Ignore,
}

/// A drag let the lock go; the owner drops it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Released;

/// How much of a window's geometry the lock answers for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The person chose the frame: all of it is defended.
    Frame,
    /// The style computes the frame from the display: only the display is defended.
    Display,
    /// Full screen and the like: nothing to lock.
    None,
}

/// The mode a window style gives. A maximized plain window is held to its display, like the styles
/// that fill or attach to the screen.
pub fn mode_for(style: i64, maximized: bool, full_screen: bool) -> Mode {
    use crate::frames::*;
    if full_screen {
        return Mode::None;
    }
    match style {
        FULL_SCREEN | LION_FULL_SCREEN => Mode::None,
        NORMAL | COMPACT | NO_TITLE_BAR | ACCESSORY if !maximized => Mode::Frame,
        _ => Mode::Display,
    }
}

/// Whether a new lock can be taken (releasing one is always possible). A window that opens on the
/// screen with the cursor has no place to pin (`Screen` = -2).
pub fn can_lock(mode: Mode, follows_cursor: bool) -> bool {
    mode != Mode::None && !follows_cursor
}

/// The window system, as far as placing windows is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    /// Windows, macOS and X11: a program reads and sets its window's place.
    Places,
    Wayland,
}

pub const WAYLAND_REFUSAL: &str = "Lock Location is not available on Linux under Wayland yet: Wayland does not let a program place its windows.";

/// Why Lock Location cannot work here, or None when it can.
pub fn refusal(session: Session) -> Option<&'static str> {
    match session {
        Session::Places => None,
        Session::Wayland => Some(WAYLAND_REFUSAL),
    }
}

const KEY_SCREEN: &str = "Location Lock Screen";
const KEY_ORDINAL: &str = "Location Lock Screen Ordinal";
const KEY_COUNT: &str = "Location Lock Screen Duplicate Count";
const KEY_SIZE: &str = "Location Lock Screen Size";
const KEY_FRAME: &str = "Location Lock Frame";

/// Writes the window's lock into its arrangement table. `this_window` is false for an arrangement
/// that describes only some tabs (Duplicate Window, a saved tab group): it opens a new window
/// later, and a lock belongs to the window instance, not to its tabs.
pub fn stamp(window: &mut Table, lock: Option<&LockLocation>, this_window: bool) {
    if let (Some(l), true) = (lock, this_window) {
        l.write(window);
    }
}

/// Where one window belongs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockLocation {
    pub display: DisplayId,
    pub display_size: (u32, u32),
    /// The frame relative to the display's origin; None pins only the display (maximized,
    /// centered and edge styles).
    pub rel: Option<Rect>,
    dormant: bool,
    /// The monitors as of the last look; a change is what the lock must not learn from.
    seen: Vec<Display>,
}

fn twins<'a>(displays: &'a [Display], key: &str) -> Vec<&'a Display> {
    let mut v: Vec<&Display> = displays.iter().filter(|d| d.key == key).collect();
    v.sort_by_key(|d| (d.rect.x, d.rect.y));
    v
}

impl LockLocation {
    /// Takes the anchor from the window's frame and monitor. None when the window is on no display.
    /// `whole_frame` keeps the frame (Frame mode); false pins only the display.
    pub fn take(frame: Rect, displays: &[Display], whole_frame: bool) -> Option<LockLocation> {
        let on = displays
            .iter()
            .find(|d| d.rect.holds_center_of(frame))
            .or_else(|| displays.iter().filter(|d| d.rect.overlap(frame) > 0).max_by_key(|d| d.rect.overlap(frame)))?;
        let t = twins(displays, &on.key);
        Some(LockLocation {
            display: DisplayId { key: on.key.clone(), ordinal: t.iter().position(|d| d.rect == on.rect).unwrap_or(0), count: t.len() },
            display_size: on.rect.size(),
            rel: whole_frame.then(|| Rect::new(frame.x - on.rect.x, frame.y - on.rect.y, frame.w, frame.h)),
            dormant: false,
            seen: displays.to_vec(),
        })
    }

    pub fn is_dormant(&self) -> bool {
        self.dormant
    }

    /// Whether the monitors are not the ones the lock last looked at.
    pub fn displays_differ(&self, displays: &[Display]) -> bool {
        self.seen != displays
    }

    /// The displays changed: stop trusting frames, at once, before anything has acted on it.
    pub fn on_displays_changed(&mut self) {
        self.dormant = true;
    }

    /// A drag of the window lets the lock go.
    pub fn on_user_drag(&mut self) -> Released {
        Released
    }

    /// The anchor display if it is attached at all, whatever its size.
    fn anchor(&mut self, displays: &[Display]) -> Option<Rect> {
        let t = twins(displays, &self.display.key);
        if t.len() != self.display.count || self.display.ordinal >= t.len() {
            // Twins came or went (or the display is gone): no telling which one it was.
            self.dormant = true;
            return None;
        }
        Some(t[self.display.ordinal].rect)
    }

    /// The anchor display if it is attached at the size it had.
    fn sized_anchor(&mut self, displays: &[Display]) -> Option<Rect> {
        let a = self.anchor(displays)?;
        if a.size() != self.display_size {
            self.dormant = true;
            return None;
        }
        Some(a)
    }

    fn look(&mut self, displays: &[Display]) {
        if self.seen != displays {
            self.seen = displays.to_vec();
            self.dormant = true;
        }
    }

    /// The window's frame changed (moved or resized).
    pub fn on_frame(&mut self, frame: Rect, displays: &[Display]) -> Action {
        self.decide(frame, displays, false)
    }

    /// The displays have settled: a dormant lock puts the whole frame back, even when the window
    /// sits at the right origin (macOS squeezes a window onto the display that is left).
    pub fn on_settled(&mut self, frame: Rect, displays: &[Display]) -> Action {
        self.decide(frame, displays, true)
    }

    fn decide(&mut self, frame: Rect, displays: &[Display], settled: bool) -> Action {
        self.look(displays);
        let Some(rel) = self.rel else {
            let Some(anchor) = self.anchor(displays) else { return Action::Ignore };
            if anchor.holds_center_of(frame) {
                self.dormant = false;
                return Action::Ignore;
            }
            // Same size where it fits, in the middle of its display; the style reshapes it there.
            let (w, h) = (frame.w.min(anchor.w), frame.h.min(anchor.h));
            return Action::Restore(Rect::new(anchor.x + ((anchor.w - w) / 2) as i32, anchor.y + ((anchor.h - h) / 2) as i32, w, h));
        };
        let Some(anchor) = self.sized_anchor(displays) else { return Action::Ignore };
        let desired = Rect::new(anchor.x + rel.x, anchor.y + rel.y, rel.w, rel.h);
        if self.dormant {
            if frame == desired {
                self.dormant = false;
                return Action::Ignore;
            }
            // A size change at the right place is not a move, and it is not learned.
            if !settled && frame.origin() == desired.origin() {
                return Action::Ignore;
            }
            return Action::Restore(desired);
        }
        if frame.size() != rel.size() {
            // A resize carries its origin with it (the size belongs to Lock Size). Learned only
            // from the anchor display.
            if anchor.holds_center_of(frame) {
                self.rel = Some(Rect::new(frame.x - anchor.x, frame.y - anchor.y, frame.w, frame.h));
                return Action::Learn;
            }
            return Action::Ignore;
        }
        if frame.origin() != desired.origin() {
            return Action::Restore(desired);
        }
        Action::Ignore
    }

    /// The lock as keys of the window's arrangement table.
    fn write(&self, window: &mut Table) {
        window.insert(KEY_SCREEN.into(), Value::String(self.display.key.clone()));
        window.insert(KEY_ORDINAL.into(), Value::Integer(self.display.ordinal as i64));
        window.insert(KEY_COUNT.into(), Value::Integer(self.display.count as i64));
        window.insert(KEY_SIZE.into(), Value::Array(vec![Value::Integer(self.display_size.0 as i64), Value::Integer(self.display_size.1 as i64)]));
        if let Some(r) = self.rel {
            window.insert(KEY_FRAME.into(), Value::Array([r.x as i64, r.y as i64, r.w as i64, r.h as i64].map(Value::Integer).to_vec()));
        }
    }

    /// The lock an arrangement carries; None for one written before this feature or with a damaged
    /// lock. It starts dormant: it cannot know what the displays did while the app was closed.
    pub fn read(window: &Table) -> Option<LockLocation> {
        let nums = |k: &str| -> Option<Vec<i64>> { window.get(k)?.as_array()?.iter().map(Value::as_integer).collect() };
        let key = window.get(KEY_SCREEN)?.as_str()?.to_string();
        let ordinal = usize::try_from(window.get(KEY_ORDINAL)?.as_integer()?).ok()?;
        let count = usize::try_from(window.get(KEY_COUNT)?.as_integer()?).ok()?;
        let size = nums(KEY_SIZE)?;
        let [w, h] = size[..] else { return None };
        let rel = match nums(KEY_FRAME) {
            None if window.contains_key(KEY_FRAME) => return None,
            None => None,
            Some(f) => {
                let [x, y, w, h] = f[..] else { return None };
                Some(Rect::new(i32::try_from(x).ok()?, i32::try_from(y).ok()?, u32::try_from(w).ok()?, u32::try_from(h).ok()?))
            }
        };
        Some(LockLocation { display: DisplayId { key, ordinal, count }, display_size: (u32::try_from(w).ok()?, u32::try_from(h).ok()?), rel, dormant: true, seen: Vec::new() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disp(key: &str, x: i32, w: u32, h: u32) -> Display {
        Display { key: key.into(), rect: Rect::new(x, 0, w, h) }
    }

    fn two() -> Vec<Display> {
        vec![disp("A", 0, 1920, 1080), disp("B", 1920, 2560, 1440)]
    }

    fn locked_on_b() -> LockLocation {
        LockLocation::take(Rect::new(2100, 100, 800, 600), &two(), true).unwrap()
    }

    #[test]
    fn a_moved_window_goes_back() {
        let mut l = locked_on_b();
        assert_eq!(l.display.key, "B");
        assert_eq!(l.rel, Some(Rect::new(180, 100, 800, 600)));
        assert_eq!(l.on_frame(Rect::new(2100, 100, 800, 600), &two()), Action::Ignore);
        assert_eq!(l.on_frame(Rect::new(300, 50, 800, 600), &two()), Action::Restore(Rect::new(2100, 100, 800, 600)));
    }

    #[test]
    fn a_resize_while_awake_is_learned() {
        let mut l = locked_on_b();
        assert_eq!(l.on_frame(Rect::new(2050, 80, 1000, 700), &two()), Action::Learn);
        assert_eq!(l.rel, Some(Rect::new(130, 80, 1000, 700)));
        // A move after that goes back to the learned frame.
        assert_eq!(l.on_frame(Rect::new(0, 0, 1000, 700), &two()), Action::Restore(Rect::new(2050, 80, 1000, 700)));
    }

    #[test]
    fn nothing_is_learned_while_dormant() {
        let mut l = locked_on_b();
        l.on_displays_changed();
        assert!(l.is_dormant());
        // A resize at the right place: not a move, and not learned.
        assert_eq!(l.on_frame(Rect::new(2100, 100, 400, 300), &two()), Action::Ignore);
        assert_eq!(l.rel, Some(Rect::new(180, 100, 800, 600)));
        assert!(l.is_dormant());
        // Still dormant after the displays settle: the whole frame goes back.
        assert_eq!(l.on_settled(Rect::new(2100, 100, 400, 300), &two()), Action::Restore(Rect::new(2100, 100, 800, 600)));
        // Once it sits where it belongs, learning resumes.
        assert_eq!(l.on_frame(Rect::new(2100, 100, 800, 600), &two()), Action::Ignore);
        assert!(!l.is_dormant());
        assert_eq!(l.on_frame(Rect::new(2100, 100, 900, 600), &two()), Action::Learn);
    }

    #[test]
    fn the_window_returns_when_its_display_comes_back() {
        let mut l = locked_on_b();
        let only_a = vec![disp("A", 0, 1920, 1080)];
        // B is unplugged and the window lands on A: the lock lies in wait.
        assert_eq!(l.on_frame(Rect::new(500, 100, 800, 600), &only_a), Action::Ignore);
        assert!(l.is_dormant());
        assert_eq!(l.rel, Some(Rect::new(180, 100, 800, 600)), "nothing learned from the squeezed frame");
        // B comes back, at a new place in the arrangement: the frame follows it.
        let moved = vec![disp("B", 0, 2560, 1440), disp("A", 2560, 1920, 1080)];
        assert_eq!(l.on_frame(Rect::new(500, 100, 800, 600), &moved), Action::Restore(Rect::new(180, 100, 800, 600)));
        assert_eq!(l.on_frame(Rect::new(180, 100, 800, 600), &moved), Action::Ignore);
        assert!(!l.is_dormant());
    }

    #[test]
    fn a_display_back_at_another_size_stays_dormant() {
        let mut l = locked_on_b();
        let other = vec![disp("A", 0, 1920, 1080), disp("B", 1920, 1920, 1080)];
        assert_eq!(l.on_frame(Rect::new(2100, 100, 800, 600), &other), Action::Ignore);
        assert!(l.is_dormant());
    }

    #[test]
    fn a_maximized_window_pins_only_its_display() {
        let mut l = LockLocation::take(Rect::new(1920, 0, 2560, 1440), &two(), false).unwrap();
        assert_eq!(l.rel, None);
        assert_eq!(l.display.key, "B");
        // Moving around on its own display is the style's business.
        assert_eq!(l.on_frame(Rect::new(2000, 50, 800, 600), &two()), Action::Ignore);
        // Pushed to the other display, it goes back to B, keeping its size.
        assert_eq!(l.on_frame(Rect::new(0, 0, 1920, 1080), &two()), Action::Restore(Rect::new(1920 + 320, 180, 1920, 1080)));
        // The display at another size still holds it: the style reshapes the window there.
        l.on_displays_changed();
        let other = vec![disp("A", 0, 1920, 1080), disp("B", 1920, 1280, 720)];
        assert_eq!(l.on_frame(Rect::new(1920, 0, 1280, 720), &other), Action::Ignore);
        assert!(!l.is_dormant());
    }

    #[test]
    fn twin_displays_are_told_apart_by_place() {
        let twins2 = vec![disp("T", 0, 1920, 1080), disp("T", 1920, 1920, 1080)];
        let mut l = LockLocation::take(Rect::new(2000, 10, 800, 600), &twins2, true).unwrap();
        assert_eq!((l.display.ordinal, l.display.count), (1, 2));
        // One twin goes away: no telling which was which.
        let one = vec![disp("T", 0, 1920, 1080)];
        assert_eq!(l.on_frame(Rect::new(80, 10, 800, 600), &one), Action::Ignore);
        assert!(l.is_dormant());
    }

    #[test]
    fn a_drag_releases_the_lock() {
        let mut l = locked_on_b();
        assert_eq!(l.on_user_drag(), Released);
    }

    #[test]
    fn a_duplicated_window_is_not_locked() {
        // The arrangement a lock writes carries it back...
        let mut t = Table::new();
        locked_on_b().write(&mut t);
        let back = LockLocation::read(&t).unwrap();
        assert!(back.is_dormant(), "a restored lock starts dormant");
        assert_eq!((back.display, back.display_size, back.rel), (locked_on_b().display, (2560, 1440), Some(Rect::new(180, 100, 800, 600))));
        // ...and one written without it (Duplicate Window, a tab group) holds none.
        assert_eq!(LockLocation::read(&Table::new()), None);
        let mut damaged = t.clone();
        damaged.insert(KEY_FRAME.into(), Value::String("x".into()));
        assert_eq!(LockLocation::read(&damaged), None);
        // Duplicate Window and a saved tab group describe tabs, not this window: no lock goes along.
        let (mut dup, mut mine) = (Table::new(), Table::new());
        stamp(&mut dup, Some(&locked_on_b()), false);
        stamp(&mut mine, Some(&locked_on_b()), true);
        assert!(dup.is_empty());
        assert!(LockLocation::read(&mine).is_some());
    }

    #[test]
    fn lock_location_reports_wayland() {
        assert_eq!(refusal(Session::Places), None);
        let why = refusal(Session::Wayland).unwrap();
        assert_eq!(why, "Lock Location is not available on Linux under Wayland yet: Wayland does not let a program place its windows.");
        // The shape every missing piece uses: "<feature> is not available on <OS> yet".
        assert!(why.starts_with("Lock Location is not available on Linux") && why.contains(" yet"));
    }

    #[test]
    fn styles_pick_how_much_is_defended() {
        use crate::frames::*;
        assert_eq!(mode_for(NORMAL, false, false), Mode::Frame);
        assert_eq!(mode_for(NO_TITLE_BAR, false, false), Mode::Frame);
        assert_eq!(mode_for(NORMAL, true, false), Mode::Display);
        for s in [MAXIMIZED, CENTERED, TOP_PERCENT, LEFT_CELLS, COMPACT_CENTERED] {
            assert_eq!(mode_for(s, false, false), Mode::Display, "{s}");
        }
        assert_eq!(mode_for(LION_FULL_SCREEN, false, false), Mode::None);
        assert_eq!(mode_for(NORMAL, false, true), Mode::None);
        assert!(can_lock(Mode::Frame, false));
        assert!(!can_lock(Mode::Frame, true), "a window that follows the cursor has no place");
        assert!(!can_lock(Mode::None, false));
    }
}
