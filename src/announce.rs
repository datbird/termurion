//! Announcements iTerm2 queues on a session (`PTYSession.m`): a program that tried to resize the
//! window when the profile forbids it, and the offer to pretty-print a hard-to-read JSON
//! selection that was just copied. Pure: the texts, the stored keys and the JSON rule.

use crate::chrome::ResizePermission;

/// A program tried to resize or move the window and the profile says no (`PS:15864-15937`).
pub const RESIZE_ID: &str = "Resize Window Announcement";
pub const RESIZE_UNFOCUSED_ID: &str = "Resize Unfocused Window Announcement";
pub const RESIZE_TEXT: &str = "A program has tried to resize the window. Allow it?";
pub const RESIZE_UNFOCUSED_TEXT: &str = "A program has tried to resize the window while this session was not active. Allow it?";
/// "Don't Show This Again" is remembered under these.
pub const RESIZE_SUPPRESS_KEY: &str = "NoSyncSuppressPromptToEnableResizing";
pub const RESIZE_UNFOCUSED_SUPPRESS_KEY: &str = "NoSyncSuppressPromptToEnableUnfocusedResizing";
/// Allow Once, Open Settings, Don't Show This Again (a leading underscore marks the shortcut key).
pub const RESIZE_BUTTONS: [&str; 3] = ["_Allow Once", "_Open Settings", "Don\u{2019}t Show This Again"];

/// The announcement for a refused resize: its id, text and stored suppression key; None when allowed.
pub fn resize_announcement(p: ResizePermission) -> Option<(&'static str, &'static str, &'static str)> {
    match p {
        ResizePermission::Allowed => None,
        ResizePermission::Denied => Some((RESIZE_ID, RESIZE_TEXT, RESIZE_SUPPRESS_KEY)),
        ResizePermission::DeniedInactive => Some((RESIZE_UNFOCUSED_ID, RESIZE_UNFOCUSED_TEXT, RESIZE_UNFOCUSED_SUPPRESS_KEY)),
    }
}

/// The JSON offer (`NaggingController.m:895-918`): its id, text and buttons, and the key set once it has been made.
pub const JSON_ID: &str = "JSONPromotion";
pub const JSON_TEXT: &str = "That's a gnarly JSON blob you've got there! Termurion can replace this hard-to-read selection with a pretty-printed value.";
pub const JSON_BUTTONS: [&str; 2] = ["Try it Now", "Dismiss"];
pub const JSON_PROMOTED_KEY: &str = "NoSyncHavePromotedJSONPrettyPrint";
/// What Try it Now says after it works (`PTYSession.m:23943-23952`) and when the selection changed.
pub const JSON_DONE_HEADING: &str = "Done!";
pub const JSON_FEATURE_LOCATION: &str = "You can find this feature under Edit > Replace Selection > Replace with Pretty-Printed JSON if you want to use it again.";
pub const JSON_SELECTION_CHANGED: &str = "Looks like the selection changed and is no longer a valid JSON object.\nYou can find this feature under Edit > Replace Selection > Replace with Pretty-Printed JSON if you want to try again.";

/// `JSONPrettyPrinter.promoteIfJSON` (`JSONPrettyPrinter.swift:20-58`): a copy of 200 to 100,000
/// characters that starts (within 20 characters) with an optional run of spaces and `[` or `{`, is
/// valid JSON, would take ten lines or more pretty-printed, and has no more than a quarter of that many
/// line breaks now.
pub fn worth_promoting(text: &str) -> bool {
    let n = text.chars().count();
    if !(200..=100_000).contains(&n) {
        return false;
    }
    let head: String = text.chars().take(20).collect();
    if !head.trim_start_matches(' ').starts_with(['[', '{']) {
        return false;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return false };
    let Ok(pretty) = serde_json::to_string_pretty(&value) else { return false };
    let desired = pretty.lines().count();
    let actual = text.matches('\n').count();
    desired >= 10 && actual <= desired / 4
}

/// Whether the JSON offer shows for a copy (iTerm2 d661a610e): not yet made, the copy worth it, and the
/// selection offering the JSON replacement (`offers_json`, asked last: it reads the selection). The offer
/// is used up only when this is true; a copy that cannot show it leaves it for a later one.
pub fn should_promote(already: bool, copied: &str, offers_json: impl FnOnce() -> bool) -> bool {
    !already && worth_promoting(copied) && offers_json()
}

// ---- offering to resume an agent conversation a restart ended (iTerm2 3b08436fa, issue 13171)

use crate::layout::PaneId;
use crate::restore_state::{AgentConversation, ResumeAgent};

/// The banner's identifier: one on a session at a time, a new one replaces the old.
pub const RESUME_ID: &str = "AgentConversationResumeOffer";
pub const RESUME_CLAUDE: &str = "Claude Code was running here before Termurion restarted. Resume the conversation?";
pub const RESUME_CODEX: &str = "Codex was running here before Termurion restarted. Resume the conversation?";
pub const RESUME: &str = "Resume";
pub const RESUME_ALL: &str = "Resume All";
pub const DONT_ASK_AGAIN: &str = "Don\u{2019}t Ask Again";
/// The advanced setting that turns the offers on (default on).
pub const RESUME_SETTING: &str = "OfferToResumeAgentConversations";

/// What a button on an offer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeAction {
    Resume,
    ResumeAll,
    DontAskAgain,
}

impl ResumeAction {
    pub fn label(self) -> &'static str {
        match self {
            ResumeAction::Resume => RESUME,
            ResumeAction::ResumeAll => RESUME_ALL,
            ResumeAction::DontAskAgain => DONT_ASK_AGAIN,
        }
    }
}

/// What the app is asked to do after the offers changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResumeEffect {
    /// Put the banner on the session (replacing any banner with `RESUME_ID`).
    Show { pane: PaneId, text: &'static str, buttons: Vec<&'static str> },
    /// Take the banner off the session.
    Dismiss { pane: PaneId },
    /// Type the command that resumes `record` into the session: `record.command(launch_dir, shell)`
    /// and a line end. Only ever from a button the person pressed.
    Type { pane: PaneId, record: AgentConversation, launch_dir: Option<String> },
    /// The person said Don't Ask Again: turn the setting off.
    Disable,
    /// A resume waits for the session's next prompt: ask the session to say when one shows.
    WatchPrompt { pane: PaneId },
}

#[derive(Clone, Debug)]
struct Offer {
    pane: PaneId,
    record: AgentConversation,
    /// Where the new shell starts.
    launch_dir: Option<String>,
    actions: Vec<ResumeAction>,
    /// When the person asked for it, while it waits for a prompt.
    since: Option<std::time::Instant>,
}

/// How long a resume the person asked for waits for the shell's first prompt. A line typed minutes
/// later, when the person has moved on, is worse than none.
pub const AWAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

/// The agent conversation each session runs, and the offers to resume them in restored sessions.
/// Offers wait until launch-time restoration has created every session it is going to, so each
/// banner knows whether there is more than one and can offer Resume All. Pure: the app applies the
/// effects it returns, and says which panes are alive and which are at a prompt.
#[derive(Debug, Default)]
pub struct ResumeOffers {
    conversations: std::collections::HashMap<PaneId, AgentConversation>,
    /// Relaunched sessions waiting for restoration to finish.
    pending: Vec<Offer>,
    /// Offers on screen.
    shown: Vec<Offer>,
    /// Resumes the person asked for before the shell had shown its first prompt: each is typed when
    /// its session's next prompt appears.
    awaiting: Vec<Offer>,
    finished: bool,
}

impl ResumeOffers {
    /// The conversation last reported running in the session.
    pub fn conversation(&self, pane: PaneId) -> Option<&AgentConversation> {
        self.conversations.get(&pane)
    }

    /// A conversation a saved session carried, back in place (no offer: the shell may still be running it).
    pub fn restore(&mut self, pane: PaneId, record: AgentConversation) {
        self.conversations.insert(pane, record);
    }

    /// The session is gone.
    pub fn forget(&mut self, pane: PaneId) {
        self.conversations.remove(&pane);
        self.pending.retain(|o| o.pane != pane);
        self.shown.retain(|o| o.pane != pane);
        self.awaiting.retain(|o| o.pane != pane);
    }

    /// Whether a resume waits for the session's next prompt.
    pub fn is_awaiting_prompt(&self, pane: PaneId) -> bool {
        self.awaiting.iter().any(|o| o.pane == pane)
    }

    /// The buttons the offer in the session shows; None when it shows none.
    pub fn actions_offered(&self, pane: PaneId) -> Option<Vec<ResumeAction>> {
        self.shown.iter().find(|o| o.pane == pane).map(|o| o.actions.clone())
    }

    /// When the oldest resume waiting for a prompt gives up: the one deadline the app wakes for.
    pub fn next_expiry(&self) -> Option<std::time::Instant> {
        self.awaiting.iter().filter_map(|o| o.since).map(|t| t + AWAIT_LIMIT).min()
    }

    /// Gives up the resumes that waited past `AWAIT_LIMIT` for a prompt that never came (no shell
    /// integration to say, a shell that never draws one). The conversation is kept, not typed.
    pub fn expire_awaiting(&mut self, now: std::time::Instant) -> Vec<PaneId> {
        let gone: Vec<PaneId> = self.awaiting.iter().filter(|o| o.since.is_some_and(|t| now.saturating_duration_since(t) >= AWAIT_LIMIT)).map(|o| o.pane).collect();
        self.awaiting.retain(|o| !gone.contains(&o.pane));
        gone
    }

    fn set_conversation(&mut self, pane: PaneId, record: Option<AgentConversation>) -> Vec<ResumeEffect> {
        let effects = self.withdraw(pane);
        match record {
            Some(r) => {
                self.conversations.insert(pane, r);
            }
            None => {
                self.conversations.remove(&pane);
            }
        }
        effects
    }

    /// The agent hook reported that the session now runs this conversation. Nothing is recorded where
    /// the conversation could not be resumed after a restart (`can_resume` false: an agent on a remote
    /// host, in a tmux pane), or for arguments that make no sense; the report still withdraws any offer:
    /// an agent has run in the session since it was made, very likely the person resuming this same
    /// conversation by hand, and typing the command into a running agent is what this prevents.
    pub fn conversation_did_start(&mut self, pane: PaneId, conversation_id: &str, agent: &str, directory: Option<&str>, transcript: Option<&str>, can_resume: bool) -> Vec<ResumeEffect> {
        let record = AgentConversation::new(agent, conversation_id, directory, transcript).filter(|_| can_resume);
        self.set_conversation(pane, record)
    }

    /// The agent hook reported that a conversation in the session ended. Only the person quitting on
    /// purpose forgets it: the agent also ends when it is killed, as while the computer shuts down, and
    /// that is what the offer is for. The ID must match, since on `/clear` the old conversation's end
    /// can arrive after the new one's start.
    pub fn conversation_did_end(&mut self, pane: PaneId, conversation_id: &str, user_quit: bool) -> Vec<ResumeEffect> {
        let same = self.conversations.get(&pane).is_some_and(|r| uuid::Uuid::parse_str(conversation_id).is_ok_and(|u| u.hyphenated().to_string().to_lowercase() == r.conversation_id));
        if user_quit && same { self.set_conversation(pane, None) } else { Vec::new() }
    }

    /// Restoring the session started a new shell with its contents, because the old job was gone.
    /// `ancestors` is the foreground job's ancestry when the session was saved. `enabled` is the
    /// setting. The checks run in this order, and a conversation that fails one past the setting is
    /// forgotten so it is not offered after every later restart.
    pub fn session_did_relaunch(&mut self, pane: PaneId, launch_dir: Option<String>, ancestors: &[String], enabled: bool, live: &dyn Fn(PaneId) -> bool) -> Vec<ResumeEffect> {
        let Some(record) = self.conversations.get(&pane).cloned() else { return Vec::new() };
        if !record.was_running(ancestors) || (enabled && (!record.directory_exists() || !record.transcript_exists())) {
            self.conversations.remove(&pane);
            return Vec::new();
        }
        if !enabled {
            return Vec::new();
        }
        let offer = Offer { pane, record, launch_dir, actions: Vec::new(), since: None };
        if !self.finished {
            self.pending.push(offer);
            return Vec::new();
        }
        // Restoration reports that it finished before every relaunched session is done starting, so
        // offers can trickle in after it. Banners already up gain Resume All.
        let others = self.live_shown(live);
        let mut effects = self.show(offer, !others.is_empty());
        for other in others.into_iter().filter(|o| !o.actions.contains(&ResumeAction::ResumeAll)) {
            self.shown.retain(|o| o.pane != other.pane);
            effects.extend(self.show(other, true));
        }
        effects
    }

    /// Launch-time restoration has created its sessions.
    pub fn restoration_did_finish(&mut self, live: &dyn Fn(PaneId) -> bool) -> Vec<ResumeEffect> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let batch: Vec<Offer> = std::mem::take(&mut self.pending).into_iter().filter(|o| live(o.pane)).collect();
        let offer_all = batch.len() + self.live_shown(live).len() > 1;
        batch.into_iter().flat_map(|o| self.show(o, offer_all)).collect()
    }

    fn live_shown(&mut self, live: &dyn Fn(PaneId) -> bool) -> Vec<Offer> {
        self.shown.retain(|o| live(o.pane));
        self.shown.clone()
    }

    fn show(&mut self, mut offer: Offer, offer_all: bool) -> Vec<ResumeEffect> {
        let text = match offer.record.agent {
            ResumeAgent::Claude => RESUME_CLAUDE,
            ResumeAgent::Codex => RESUME_CODEX,
        };
        offer.actions = if offer_all { vec![ResumeAction::Resume, ResumeAction::ResumeAll, ResumeAction::DontAskAgain] } else { vec![ResumeAction::Resume, ResumeAction::DontAskAgain] };
        let effect = ResumeEffect::Show { pane: offer.pane, text, buttons: offer.actions.iter().map(|a| a.label()).collect() };
        // One banner per session: a new one replaces the old.
        self.shown.retain(|o| o.pane != offer.pane);
        self.shown.push(offer);
        vec![effect]
    }

    /// The banner could not be put up (the session already has more banners than it holds): it is not
    /// on screen, so Resume All must not act on it.
    pub fn not_shown(&mut self, pane: PaneId) {
        self.shown.retain(|o| o.pane != pane);
    }

    /// A button of the offer in the session was pressed (`Some`), or its banner was closed (`None`).
    /// `ready` says whether the session is at a prompt, or has no shell integration to say.
    pub fn answered(&mut self, pane: PaneId, button: Option<&str>, live: &dyn Fn(PaneId) -> bool, ready: &dyn Fn(PaneId) -> bool) -> Vec<ResumeEffect> {
        let Some(offer) = self.shown.iter().find(|o| o.pane == pane).cloned() else { return Vec::new() };
        let action = button.and_then(|b| offer.actions.iter().copied().find(|a| a.label() == b));
        match action {
            Some(ResumeAction::Resume) => self.resume(pane, ready),
            Some(ResumeAction::ResumeAll) => {
                let mut effects = Vec::new();
                for o in self.live_shown(live) {
                    effects.extend(self.resume(o.pane, ready));
                    if o.pane != pane {
                        effects.push(ResumeEffect::Dismiss { pane: o.pane });
                    }
                }
                effects
            }
            Some(ResumeAction::DontAskAgain) => {
                let mut effects = vec![ResumeEffect::Disable];
                for o in self.live_shown(live) {
                    if o.pane != pane {
                        effects.push(ResumeEffect::Dismiss { pane: o.pane });
                    }
                    self.go_away(o.pane);
                }
                effects
            }
            // Closing the offer declines it, so the conversation is forgotten rather than offered
            // again after the next restart.
            None => {
                self.go_away(pane);
                Vec::new()
            }
        }
    }

    /// The offer in the session is over without a resume: its banner is gone, and the conversation is
    /// forgotten unless the hook replaced it since or a resume waits for a prompt.
    fn go_away(&mut self, pane: PaneId) {
        let Some(i) = self.shown.iter().position(|o| o.pane == pane) else { return };
        let offer = self.shown.remove(i);
        if self.conversations.get(&pane) == Some(&offer.record) && !self.is_awaiting_prompt(pane) {
            self.conversations.remove(&pane);
        }
    }

    /// Types the command, unless the shell has not shown its first prompt yet: then at its next prompt.
    /// Without shell integration there is no telling, and the person asked for it.
    fn resume(&mut self, pane: PaneId, ready: &dyn Fn(PaneId) -> bool) -> Vec<ResumeEffect> {
        let Some(i) = self.shown.iter().position(|o| o.pane == pane) else { return Vec::new() };
        let mut offer = self.shown.remove(i);
        if !ready(pane) {
            offer.since = Some(std::time::Instant::now());
            self.awaiting.push(offer);
            return vec![ResumeEffect::WatchPrompt { pane }];
        }
        self.type_into(offer)
    }

    fn type_into(&mut self, offer: Offer) -> Vec<ResumeEffect> {
        // The hook may have replaced the conversation since the offer was made.
        if self.conversations.get(&offer.pane) != Some(&offer.record) {
            return Vec::new();
        }
        self.conversations.remove(&offer.pane);
        vec![ResumeEffect::Type { pane: offer.pane, record: offer.record, launch_dir: offer.launch_dir }]
    }

    /// The session's shell finished drawing a prompt.
    pub fn prompt_did_show(&mut self, pane: PaneId, live: &dyn Fn(PaneId) -> bool) -> Vec<ResumeEffect> {
        self.awaiting.retain(|o| live(o.pane));
        match self.awaiting.iter().position(|o| o.pane == pane) {
            Some(i) => {
                let offer = self.awaiting.remove(i);
                self.type_into(offer)
            }
            None => Vec::new(),
        }
    }

    /// Drops what waited on the session: a new report replaces its offer.
    fn withdraw(&mut self, pane: PaneId) -> Vec<ResumeEffect> {
        self.pending.retain(|o| o.pane != pane);
        self.awaiting.retain(|o| o.pane != pane);
        if self.shown.iter().any(|o| o.pane == pane) {
            self.shown.retain(|o| o.pane != pane);
            return vec![ResumeEffect::Dismiss { pane }];
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_resize_names_its_announcement() {
        assert_eq!(resize_announcement(ResizePermission::Allowed), None);
        assert_eq!(resize_announcement(ResizePermission::Denied), Some((RESIZE_ID, RESIZE_TEXT, RESIZE_SUPPRESS_KEY)));
        assert_eq!(resize_announcement(ResizePermission::DeniedInactive).map(|a| a.2), Some("NoSyncSuppressPromptToEnableUnfocusedResizing"));
    }

    /// iTerm2 d661a610e: a copy whose selection offers no JSON replacement (a box selection, text
    /// that did not start at column 0, a selection that changed) leaves the one-time offer for
    /// the next copy; one that does shows it, and only then is it used up.
    #[test]
    fn the_json_promotion_is_used_only_when_shown() {
        let blob = format!("[{}]", (0..60).map(|i| format!("{{\"k\":{i}}}")).collect::<Vec<_>>().join(","));
        let used_up = std::cell::Cell::new(false);
        let copy = |text: &str, offers: bool| {
            let shown = should_promote(used_up.get(), text, || offers);
            used_up.set(used_up.get() || shown);
            shown
        };
        assert!(!copy(&blob, false), "the selection offers no JSON replacement: not shown");
        assert!(!used_up.get(), "so the offer is still there");
        assert!(!copy("{\"a\":1}", true), "not hard to read: not shown, not used up");
        assert!(!used_up.get());
        assert!(copy(&blob, true), "shown");
        assert!(used_up.get());
        assert!(!copy(&blob, true), "once ever");
        // The selection is read last, only for a copy that is worth offering.
        let mut asked = false;
        assert!(!should_promote(false, "short", || { asked = true; true }));
        assert!(!asked);
    }

    #[test]
    fn json_is_promoted_only_when_it_is_hard_to_read() {
        let one_line = format!("[{}]", (0..60).map(|i| format!("{{\"k\":{i}}}")).collect::<Vec<_>>().join(","));
        assert!(worth_promoting(&one_line));
        assert!(!worth_promoting("{\"a\":1}"), "too short");
        assert!(!worth_promoting(&format!("x{one_line}")), "does not start like JSON");
        assert!(!worth_promoting(&format!("[{}", "1,".repeat(200))), "not valid");
        let readable = serde_json::to_string_pretty(&serde_json::from_str::<serde_json::Value>(&one_line).unwrap()).unwrap();
        assert!(!worth_promoting(&readable), "already has its line breaks");
    }

    // ---- offering to resume an agent conversation a restart ended

    use crate::test_tmp::TempDir;

    const ID1: &str = "0a1b2c3d-0000-4000-8000-000000000001";
    const ID2: &str = "0a1b2c3d-0000-4000-8000-000000000002";

    /// A folder and a transcript that exist, as the agent leaves them.
    fn files(name: &str) -> (TempDir, String, String) {
        let dir = TempDir::new(name);
        let transcript = dir.join("t.jsonl");
        std::fs::write(&transcript, "{}").unwrap();
        let d = dir.path().to_string_lossy().into_owned();
        (dir, d, transcript.to_string_lossy().into_owned())
    }

    fn alive(_: PaneId) -> bool {
        true
    }

    fn at_prompt(_: PaneId) -> bool {
        true
    }

    fn shows(effects: &[ResumeEffect]) -> Vec<(PaneId, Vec<&'static str>)> {
        effects.iter().filter_map(|e| if let ResumeEffect::Show { pane, buttons, .. } = e { Some((*pane, buttons.clone())) } else { None }).collect()
    }

    fn running(o: &mut ResumeOffers, pane: PaneId, id: &str, dir: &str, transcript: &str) {
        let e = o.conversation_did_start(pane, id, "claude", Some(dir), Some(transcript), true);
        assert!(e.is_empty());
    }

    const ANCESTORS: [&str; 2] = ["claude", "zsh"];

    fn ancestors() -> Vec<String> {
        ANCESTORS.iter().map(|s| s.to_string()).collect()
    }

    /// After a restart that ended the agent, the restored session offers to resume it: Resume, and
    /// Resume All when several do, and Don't Ask Again. Nothing is typed unless the person asks.
    #[test]
    fn a_restart_offers_to_resume_the_conversation() {
        let (_g, dir, transcript) = files("resume-offer");
        let mut o = ResumeOffers::default();
        running(&mut o, 1, ID1, &dir, &transcript);
        // Before restoration has created every session nothing shows: the banner has to know how many there are.
        assert!(o.session_did_relaunch(1, Some(dir.clone()), &ancestors(), true, &alive).is_empty());
        let e = o.restoration_did_finish(&alive);
        assert_eq!(e, vec![ResumeEffect::Show { pane: 1, text: RESUME_CLAUDE, buttons: vec!["Resume", "Don\u{2019}t Ask Again"] }]);
        assert_eq!(RESUME_CLAUDE, "Claude Code was running here before Termurion restarted. Resume the conversation?");
        assert_eq!(RESUME_CODEX, "Codex was running here before Termurion restarted. Resume the conversation?");
        assert_eq!(o.actions_offered(1), Some(vec![ResumeAction::Resume, ResumeAction::DontAskAgain]));
        // Nothing was typed. Resume types the command, once, and forgets the conversation.
        let e = o.answered(1, Some("Resume"), &alive, &at_prompt);
        assert_eq!(e.len(), 1);
        let ResumeEffect::Type { pane, record, launch_dir } = &e[0] else { panic!("{e:?}") };
        assert_eq!((*pane, launch_dir.as_deref()), (1, Some(dir.as_str())));
        assert_eq!(record.command(launch_dir.as_deref(), crate::pathnav::Shell::Posix), format!("claude --resume {ID1}"));
        assert!(o.conversation(1).is_none());
        assert!(o.answered(1, Some("Resume"), &alive, &at_prompt).is_empty(), "a second press types nothing");
    }

    #[test]
    fn several_offers_gain_resume_all_and_it_resumes_each() {
        let (_g, dir, transcript) = files("resume-all");
        let mut o = ResumeOffers::default();
        for (pane, id) in [(1, ID1), (2, ID2)] {
            running(&mut o, pane, id, &dir, &transcript);
            o.session_did_relaunch(pane, None, &ancestors(), true, &alive);
        }
        let e = o.restoration_did_finish(&alive);
        let all = vec!["Resume", "Resume All", "Don\u{2019}t Ask Again"];
        assert_eq!(shows(&e), vec![(1, all.clone()), (2, all)]);
        let e = o.answered(1, Some("Resume All"), &alive, &at_prompt);
        let typed: Vec<PaneId> = e.iter().filter_map(|x| if let ResumeEffect::Type { pane, .. } = x { Some(*pane) } else { None }).collect();
        assert_eq!(typed, vec![1, 2]);
        assert!(e.contains(&ResumeEffect::Dismiss { pane: 2 }), "the other banner goes");
        // An offer that trickles in after restoration finished puts Resume All on the banners up already.
        let mut o = ResumeOffers::default();
        running(&mut o, 1, ID1, &dir, &transcript);
        o.session_did_relaunch(1, None, &ancestors(), true, &alive);
        o.restoration_did_finish(&alive);
        running(&mut o, 2, ID2, &dir, &transcript);
        let e = o.session_did_relaunch(2, None, &ancestors(), true, &alive);
        assert_eq!(shows(&e).len(), 2);
        assert!(shows(&e).iter().all(|(_, b)| b.contains(&"Resume All")), "{e:?}");
    }

    #[test]
    fn the_resume_setting_off_offers_nothing() {
        let (_g, dir, transcript) = files("resume-off");
        let mut o = ResumeOffers::default();
        running(&mut o, 1, ID1, &dir, &transcript);
        assert!(o.session_did_relaunch(1, None, &ancestors(), false, &alive).is_empty());
        assert!(o.restoration_did_finish(&alive).is_empty(), "nothing is waiting");
        assert!(o.actions_offered(1).is_none());
        assert!(o.conversation(1).is_some(), "the conversation is kept for when the setting is back on");
        // The setting's row: Advanced > Session, on by default, with iTerm2's text.
        let row = crate::schema::find_global(RESUME_SETTING).expect("the setting");
        assert_eq!((row.tab.as_str(), row.section.as_str(), row.default.clone()), ("Advanced", "Session", Some(toml::Value::Boolean(true))));
        assert_eq!(row.label, "Offer to resume Claude Code and Codex conversations that a restart ended.");
        // Don't Ask Again turns it off, takes every banner down and forgets what was offered.
        let mut o = ResumeOffers::default();
        for (pane, id) in [(1, ID1), (2, ID2)] {
            running(&mut o, pane, id, &dir, &transcript);
            o.session_did_relaunch(pane, None, &ancestors(), true, &alive);
        }
        o.restoration_did_finish(&alive);
        let e = o.answered(2, Some("Don\u{2019}t Ask Again"), &alive, &at_prompt);
        assert!(e.contains(&ResumeEffect::Disable) && e.contains(&ResumeEffect::Dismiss { pane: 1 }));
        assert!(o.conversation(1).is_none() && o.conversation(2).is_none());
    }

    /// An offer is made only when the agent was running when the state was saved, and its folder and
    /// transcript are still there; and a report from the hook, or a closed banner, ends it.
    #[test]
    fn an_offer_needs_a_running_agent_and_its_files() {
        let (_g, dir, transcript) = files("resume-checks");
        let mut o = ResumeOffers::default();
        // Not running when saved: a crash or an exit the hook did not see. Forgotten.
        running(&mut o, 1, ID1, &dir, &transcript);
        assert!(o.session_did_relaunch(1, None, &["node".to_string(), "zsh".to_string()], true, &alive).is_empty());
        assert!(o.conversation(1).is_none());
        // The agent's own name, with a platform suffix, counts; another program's does not.
        let c = crate::restore_state::AgentConversation::new("codex", ID1, None, None).unwrap();
        for (names, yes) in [(&["codex-x86_64-pc-windows-msvc.exe"][..], true), (&["/usr/bin/codex"], true), (&["codex.js"], true), (&["codexer"], false), (&["node", "bash"], false), (&[], false)] {
            let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
            assert_eq!(c.was_running(&names), yes, "{names:?}");
        }
        // The folder is gone, or the agent never wrote the transcript.
        running(&mut o, 2, ID1, "/no/such/folder/anywhere", &transcript);
        o.session_did_relaunch(2, None, &ancestors(), true, &alive);
        assert!(o.conversation(2).is_none());
        running(&mut o, 3, ID1, &dir, &format!("{dir}/missing.jsonl"));
        o.session_did_relaunch(3, None, &ancestors(), true, &alive);
        assert!(o.conversation(3).is_none());
        // A session with nothing reported has nothing to offer.
        assert!(o.session_did_relaunch(4, None, &ancestors(), true, &alive).is_empty());
        // Remote and tmux sessions, bad ids and unknown agents record nothing.
        assert!(o.conversation_did_start(5, ID1, "claude", None, None, false).is_empty() && o.conversation(5).is_none());
        o.conversation_did_start(5, "not-a-uuid", "claude", None, None, true);
        o.conversation_did_start(5, ID1, "vim", None, None, true);
        assert!(o.conversation(5).is_none());
        // Closing the banner declines: the conversation is forgotten.
        running(&mut o, 6, ID1, &dir, &transcript);
        o.session_did_relaunch(6, None, &ancestors(), true, &alive);
        o.restoration_did_finish(&alive);
        assert!(o.answered(6, None, &alive, &at_prompt).is_empty());
        assert!(o.conversation(6).is_none() && o.actions_offered(6).is_none());
        // The hook reporting again withdraws the banner (the person resumed by hand), and one that quit on purpose forgets it.
        running(&mut o, 7, ID1, &dir, &transcript);
        let e = o.session_did_relaunch(7, None, &ancestors(), true, &alive);
        assert_eq!(shows(&e).len(), 1);
        assert_eq!(o.conversation_did_start(7, ID2, "claude", Some(&dir), None, true), vec![ResumeEffect::Dismiss { pane: 7 }]);
        assert_eq!(o.conversation(7).map(|c| c.conversation_id.as_str()), Some(ID2));
        assert!(o.conversation_did_end(7, ID1, true).is_empty(), "the old conversation's end arrives late");
        assert!(o.conversation(7).is_some());
        assert!(o.conversation_did_end(7, ID2, false).is_empty() && o.conversation(7).is_some(), "killed, not quit");
        o.conversation_did_end(7, &ID2.to_uppercase(), true);
        assert!(o.conversation(7).is_none());
    }

    /// A resume the person asked for before the shell showed its first prompt waits for it.
    #[test]
    fn a_resume_before_the_first_prompt_waits_for_it() {
        let (_g, dir, transcript) = files("resume-wait");
        let mut o = ResumeOffers::default();
        running(&mut o, 1, ID1, &dir, &transcript);
        o.session_did_relaunch(1, None, &ancestors(), true, &alive);
        o.restoration_did_finish(&alive);
        assert_eq!(o.answered(1, Some("Resume"), &alive, &|_| false), vec![ResumeEffect::WatchPrompt { pane: 1 }]);
        assert!(o.is_awaiting_prompt(1) && o.next_expiry().is_some());
        assert!(o.conversation(1).is_some(), "kept until it is typed");
        assert!(matches!(o.prompt_did_show(1, &alive).as_slice(), [ResumeEffect::Type { pane: 1, .. }]));
        assert!(o.next_expiry().is_none() && o.conversation(1).is_none());
        // The hook replacing the conversation in the meantime cancels it.
        running(&mut o, 2, ID1, &dir, &transcript);
        o.session_did_relaunch(2, None, &ancestors(), true, &alive);
        o.restoration_did_finish(&alive);
        let late = ResumeOffers::default();
        drop(late);
        o.answered(2, Some("Resume"), &alive, &|_| false);
        o.conversation_did_start(2, ID2, "claude", Some(&dir), None, true);
        assert!(o.next_expiry().is_none() && o.prompt_did_show(2, &alive).is_empty());
        // A session that went away takes its offer with it.
        o.forget(2);
        assert!(o.conversation(2).is_none());
        // A resume that never gets its prompt is given up after the limit, and typed never.
        running(&mut o, 3, ID1, &dir, &transcript);
        o.session_did_relaunch(3, None, &ancestors(), true, &alive);
        o.restoration_did_finish(&alive);
        o.answered(3, Some("Resume"), &alive, &|_| false);
        let at = o.next_expiry().unwrap();
        assert!(o.expire_awaiting(at - std::time::Duration::from_secs(1)).is_empty() && o.is_awaiting_prompt(3));
        assert_eq!(o.expire_awaiting(at), vec![3]);
        assert!(!o.is_awaiting_prompt(3) && o.prompt_did_show(3, &alive).is_empty());
        assert!(o.conversation(3).is_some(), "kept, not typed");
    }
}
