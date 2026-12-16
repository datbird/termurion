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
    /// The audio script reported at all (installed or not) in this document.
    audio_reported: bool,
    /// The audio script was handed to this document already (`take_audio_injection`).
    audio_injected: bool,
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

    /// A mute of a showing document whose audio script never reported (none was installed when it
    /// loaded): true once per document, and the caller runs the script in it then. The script's
    /// own report then lets the mute through, as at a load.
    pub fn take_audio_injection(&mut self) -> bool {
        if self.audio_reported || self.audio_injected {
            return false;
        }
        self.audio_injected = true;
        true
    }

    /// The main frame committed a document: whatever the old one reported no longer holds.
    pub fn on_main_frame_commit(&mut self) {
        self.notification = false;
        self.geolocation = false;
        self.audio = false;
        self.audio_reported = false;
        self.audio_injected = false;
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

    #[test]
    fn a_document_with_no_audio_report_gets_the_script_once() {
        let mut s = BridgeState::default();
        assert!(s.take_audio_injection(), "nothing reported: run the script");
        assert!(!s.take_audio_injection(), "once per document");
        assert!(!s.may_call(Bridge::Audio), "the injection itself allows no call");
        s.on_report(Bridge::Audio, true);
        assert!(s.may_call(Bridge::Audio));
        s.on_main_frame_commit();
        s.on_report(Bridge::Audio, false);
        assert!(!s.take_audio_injection(), "a skipped report is a report: the page is left alone");
        s.on_main_frame_commit();
        assert!(s.take_audio_injection(), "a new document starts over");
    }
}
