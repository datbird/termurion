//! Which of the page-world bridge scripts really installed in the main frame's current document
//! (iTerm2 90fa1579c). The notification and geolocation scripts leave alone a page that looks like
//! a challenge, and any page can look like one by carrying a `__cf_chl_` query key. Such a page can
//! define `window.iTermNotificationHandler` and `window.iTermGeolocationHandler` itself, so the app
//! makes a call into the main frame that nobody asked for only after that frame's script reported
//! that it installed. A main frame commit forgets the report: a page shown again from the
//! back-forward cache runs no script, so it reports nothing and gets no call.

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
}

impl BridgeState {
    pub fn on_report(&mut self, bridge: Bridge, installed: bool) {
        match bridge {
            Bridge::Notification => self.notification = installed,
            Bridge::Geolocation => self.geolocation = installed,
            Bridge::Audio => self.audio = installed,
        }
    }

    /// The main frame committed a document: whatever the old one reported no longer holds.
    pub fn on_main_frame_commit(&mut self) {
        self.notification = false;
        self.geolocation = false;
        self.audio = false;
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
    fn audio_report_is_its_own() {
        let mut s = BridgeState::default();
        s.on_report(Bridge::Audio, true);
        assert!(s.may_call(Bridge::Audio));
        assert!(!s.may_call(Bridge::Notification));
        s.on_report(Bridge::Audio, false);
        assert!(!s.may_call(Bridge::Audio));
    }
}
