//! Which of the page-world bridge scripts really installed in the main frame's current document
//! (iTerm2 90fa1579c). The notification and geolocation scripts leave alone a page that looks like
//! a challenge, and any page can look like one by carrying a `__cf_chl_` query key. Such a page can
//! define `window.iTermNotificationHandler` and `window.iTermGeolocationHandler` itself, so the app
//! makes a call into the main frame that nobody asked for only after that frame's script reported
//! that it installed. A main frame commit forgets the report: a page shown again from the
//! back-forward cache runs no script, so it reports nothing and gets no call. A mute is the one
//! exception (`main_frame_audio`): it carries only a secret that reports nothing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bridge {
    Notification,
    Geolocation,
    /// The audio muting script (`mute-audio.js`), which also leaves challenge frames alone.
    Audio,
}

#[derive(Debug, Default)]
pub struct BridgeState {
    notification: bool,
    geolocation: bool,
    audio: bool,
    /// The audio script reported at all (installed or not) in this document.
    audio_reported: bool,
}

/// What a mute or unmute does in the main frame (`main_frame_audio`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainAudio {
    /// Our script reported that it installed: call it.
    Call,
    /// Nothing reported: run a late copy where the page has no muting object, then call. This is
    /// also a page back from the back-forward cache, whose late copy cannot report again.
    InstallThenCall,
    /// The script reported that it left the page alone.
    Leave,
}

/// Whether a late mute copy's `scriptLoaded` counts: from the main frame, with the one-shot secret,
/// once (the slot is emptied).
pub fn take_late_report(late: &mut Option<String>, main: bool, provided: &str) -> bool {
    let ok = main && late.as_deref().is_some_and(|s| secret_matches(s, provided));
    if ok {
        *late = None;
    }
    ok
}

/// Whether a message says audio started. Only the install-time secret counts, never a late copy's.
pub fn audio_started(enabled: bool, audio_secret: &str, provided: &str, event: &str) -> bool {
    enabled && secret_matches(audio_secret, provided) && matches!(event, "play" | "audioContextCreated")
}

/// Constant-time comparison for per-view 32-char secrets.
pub fn secret_matches(expected: &str, provided: &str) -> bool {
    if expected.is_empty() || expected.len() != provided.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in expected.bytes().zip(provided.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

impl BridgeState {
    pub fn on_report(&mut self, bridge: Bridge, installed: bool) {
        match bridge {
            Bridge::Notification => self.notification = installed,
            Bridge::Geolocation => self.geolocation = installed,
            Bridge::Audio => {
                self.audio = installed;
                self.audio_reported = true;
            }
        }
    }

    pub fn main_frame_audio(&self) -> MainAudio {
        match (self.audio, self.audio_reported) {
            (true, _) => MainAudio::Call,
            (false, true) => MainAudio::Leave,
            (false, false) => MainAudio::InstallThenCall,
        }
    }

    /// The main frame committed a document: whatever the old one reported no longer holds.
    pub fn on_main_frame_commit(&mut self) {
        self.notification = false;
        self.geolocation = false;
        self.audio = false;
        self.audio_reported = false;
    }

    pub fn may_call(&self, bridge: Bridge) -> bool {
        match bridge {
            Bridge::Notification => self.notification,
            Bridge::Geolocation => self.geolocation,
            Bridge::Audio => self.audio,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_report_means_no_call() {
        let s = BridgeState::default();
        assert!(!s.may_call(Bridge::Notification));
        assert!(!s.may_call(Bridge::Geolocation));
        assert!(!s.may_call(Bridge::Audio));
    }

    #[test]
    fn installed_report_allows_calls() {
        let mut s = BridgeState::default();
        s.on_report(Bridge::Notification, true);
        assert!(s.may_call(Bridge::Notification));
        assert!(!s.may_call(Bridge::Geolocation));
    }

    #[test]
    fn skipped_report_blocks_calls() {
        let mut s = BridgeState::default();
        s.on_report(Bridge::Geolocation, false);
        assert!(!s.may_call(Bridge::Geolocation));
        s.on_report(Bridge::Notification, true);
        s.on_report(Bridge::Notification, false);
        assert!(!s.may_call(Bridge::Notification));
    }

    #[test]
    fn commit_without_report_stops_unasked_calls() {
        let mut s = BridgeState::default();
        s.on_report(Bridge::Notification, true);
        s.on_report(Bridge::Geolocation, true);
        s.on_report(Bridge::Audio, true);
        s.on_main_frame_commit();
        assert!(!s.may_call(Bridge::Notification));
        assert!(!s.may_call(Bridge::Geolocation));
        assert!(!s.may_call(Bridge::Audio));
    }

    #[test]
    fn a_late_secret_is_refused_a_second_time() {
        let mut late = Some("once".to_string());
        assert!(!take_late_report(&mut late, false, "once"), "a subframe's report never counts");
        assert!(!take_late_report(&mut late, true, "other"));
        assert!(take_late_report(&mut late, true, "once"), "neither refusal used it up");
        assert!(!take_late_report(&mut late, true, "once"), "once only");
    }

    #[test]
    fn a_late_secret_is_refused_for_play() {
        assert!(audio_started(true, "long", "long", "play"));
        assert!(audio_started(true, "long", "long", "audioContextCreated"));
        assert!(!audio_started(true, "long", "once", "play"));
        assert!(!audio_started(true, "long", "once", "audioContextCreated"));
        assert!(!audio_started(false, "long", "long", "play"), "permissions off");
        assert!(!audio_started(true, "long", "long", "pause"));
    }

    #[test]
    fn a_mute_installs_the_script_only_where_nothing_reported() {
        let mut s = BridgeState::default();
        assert_eq!(s.main_frame_audio(), MainAudio::InstallThenCall, "never reported, or back from the cache");
        s.on_report(Bridge::Audio, true);
        assert_eq!(s.main_frame_audio(), MainAudio::Call);
        s.on_report(Bridge::Audio, false);
        assert_eq!(s.main_frame_audio(), MainAudio::Leave, "a skipped report: the page is left alone");
        s.on_main_frame_commit();
        assert_eq!(s.main_frame_audio(), MainAudio::InstallThenCall);
    }

    #[test]
    fn audio_report_is_its_own() {
        let mut s = BridgeState::default();
        s.on_report(Bridge::Audio, true);
        assert!(s.may_call(Bridge::Audio));
        assert!(!s.may_call(Bridge::Notification));
        s.on_report(Bridge::Audio, false);
        assert!(!s.may_call(Bridge::Audio));
    }
}
