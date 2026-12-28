//! Keys under the focused pane's key reporting protocol: presses, repeats, releases, and
//! modifier keys (kitty's flags, modifyOtherKeys, CSI u, raw key reporting).

use winit::keyboard::{Key as WKey, NamedKey};

use super::*;
use crate::keyproto::{self, KeyMode, Kind, Modifier};

impl App {
    /// Remap modifiers globally is off: Termurion remaps only the keys it receives
    /// (`iTermApplication.m:252-285`), and Windows' own chords see the physical keys.
    pub(super) fn remap_in_app_on(&self) -> bool {
        !self.globals.bool("RemapModifiersGlobally")
    }

    /// Sets the modifiers every key reader sees (`mods`, `sides`, the Alt side) from the physical
    /// ones: remapped through the tags when remapping is off globally, as they are otherwise
    /// (with the remap global, Windows already delivers remapped keys).
    pub(super) fn apply_remapped_mods(&mut self) {
        let (mods, sides) = if self.remap_in_app_on() {
            crate::remap::remap_in_app(&crate::remap::Tags::from_globals(&self.globals), self.phys_mods, self.phys_sides)
        } else {
            (self.phys_mods, self.phys_sides)
        };
        let tag = self.globals.int("FunctionKey");
        crate::macinput::set_fn_tag(tag);
        let (mods, sides) = crate::macinput::fn_remap(tag, crate::macinput::fn_held(), mods, sides);
        self.mods = mods;
        self.sides = sides;
        if mods.alt {
            self.alt_side = if sides.ralt { AltSide::Right } else { AltSide::Left };
        }
        self.sync_option_sides();
    }

    /// M1, N4: which Option sides of the focused session send their keys themselves, for the
    /// macOS input context bypass, which reads the held side from each key down's own flags.
    pub(super) fn sync_option_sides(&self) {
        let (left, right) = self.focused_id().and_then(|p| self.key_options_of(p)).map_or((false, false), |(o, _)| (o.left_option != 0, o.right_option != 0));
        crate::platform::keys::set_option_sides_send(left, right);
    }

    /// The Remap modifiers setting changed: the hook follows it, and the modifiers are read again.
    pub(super) fn remap_setting_changed(&mut self) {
        crate::platform::keys::set_remap_global(!self.remap_in_app_on());
        self.apply_remapped_mods();
    }

    /// The modifiers a pointer press sees: the shortcut key's own keys held with a click are Cmd
    /// (Cmd+click opens a link).
    pub(super) fn pointer_mods(&self) -> Mods {
        let l = crate::shortcut_key::mode().logical(self.mods);
        // Cmd+Ctrl is a keyboard chord only: Ctrl+Alt held with a click is what it always was.
        if l.cmd && l.ctrl { self.mods } else { l }
    }

    /// The Cmd chord a key press makes with the shortcut key's own modifiers (Ctrl+Shift+D is
    /// Cmd+D; Alt+Shift+PgUp is Cmd+Option+Shift+[, a chord with no pair of its own), when Termurion has a command, mapping or shortcut for it. Anything else is not a
    /// shortcut and goes on to the terminal with the keys as pressed, whatever key reporting the
    /// program asked for: iTerm2's menu key equivalents come before the terminal's key handler
    /// too (`PTYTextView.m:731`), so a bound shortcut is never sent to the program.
    pub(super) fn shortcut_chord(&self, ev: &KeyEvent) -> Option<crate::menus::Chord> {
        if ev.state != ElementState::Pressed {
            return None;
        }
        let types = ev.text.as_deref().is_some_and(|t| t.chars().any(|c| !c.is_control()));
        let key = crate::platform::key_record::chord_key_of(ev)?;
        // The chords this press can be, the moved ones first: the Win key is held for none of them.
        let candidates = crate::shortcut_key::mode().press_chords(self.mods, types, &key);
        if candidates.is_empty() {
            return None;
        }
        let snapshot = self.route_snapshot.read().unwrap_or_else(|e| e.into_inner());
        // The person's own mapping for these very keys (a literal Ctrl+Shift+X) runs first, as
        // iTerm2 runs key mappings before the menu's key equivalents: it is not the Cmd chord.
        if crate::keystroke::from_key_event(ev, self.mods).is_some_and(|pressed| snapshot.literal_wins(&pressed)) {
            return None;
        }
        candidates.into_iter().find(|chord| crate::keyroute::chord_bound(&snapshot, chord))
    }

    /// Whether this press is F11 with nothing claiming it: full screen in every shortcut key mode
    /// (`shortcut_key::f11_toggles_full_screen`). A profile or global key mapping, or the Leader,
    /// for F11 comes first, as it does for every other app-level chord.
    pub(super) fn full_screen_key(&self, ev: &KeyEvent) -> bool {
        if ev.state != ElementState::Pressed || ev.repeat || self.leader_on {
            return false;
        }
        let is_f11 = matches!(ev.logical_key, WKey::Named(NamedKey::F11));
        if !is_f11 || !crate::shortcut_key::f11_toggles_full_screen(true, self.mods, false) {
            return false;
        }
        let Some(stroke) = crate::keystroke::from_key_event(ev, self.mods) else { return false };
        let claimed = self.with_route(|c| !matches!(crate::keyroute::route(c, &crate::keyroute::Press { stroke, digit: None }), crate::keyroute::Route::Terminal));
        crate::shortcut_key::f11_toggles_full_screen(true, self.mods, claimed)
    }

    /// Whether this press is Ctrl+V with nothing claiming it: Edit > Paste in every shortcut key
    /// mode (`shortcut_key::ctrl_v_pastes`). A key mapping or the Leader comes first, and Copy
    /// Mode keeps Ctrl+V for its box selection.
    pub(super) fn paste_key(&self, ev: &KeyEvent) -> bool {
        if ev.state != ElementState::Pressed || self.leader_on {
            return false;
        }
        let is_v = crate::platform::key_record::chord_key_of(ev) == Some(crate::menus::ChordKey::Char('v'));
        if !crate::shortcut_key::ctrl_v_pastes(is_v, self.mods, false, false) {
            return false;
        }
        let Some(stroke) = crate::keystroke::from_key_event(ev, self.mods) else { return false };
        let claimed = self.with_route(|c| !matches!(crate::keyroute::route(c, &crate::keyroute::Press { stroke, digit: None }), crate::keyroute::Route::Terminal));
        let in_copy_mode = self.focused_id().is_some_and(|id| self.copy_modes.contains_key(&id));
        crate::shortcut_key::ctrl_v_pastes(is_v, self.mods, claimed, in_copy_mode)
    }

    /// The Shortcut key setting changed: the hook, the key path and the menu text follow it.
    pub(super) fn shortcut_key_changed(&mut self) {
        let now = crate::shortcut_key::ShortcutKey::from_globals(&self.globals);
        if now != crate::shortcut_key::mode() {
            crate::shortcut_key::set_mode(now);
            self.refresh_chord_text();
        }
    }

    /// `ev` with the text and character a remapped modifier calls for, when remapping is off and
    /// the remap changed what is held: Alt remapped as Control types Ctrl+C's byte, Control remapped
    /// as Alt types the plain letter. None when nothing differs.
    pub(super) fn remapped_key(&self, ev: &KeyEvent) -> Option<KeyEvent> {
        use winit::platform::scancode::PhysicalKeyExtScancode;
        let changed = self.mods.ctrl != self.phys_mods.ctrl || self.mods.alt != self.phys_mods.alt;
        if !self.remap_in_app_on() || !changed || ev.state != ElementState::Pressed {
            return None;
        }
        let vk = crate::platform::keys::vk_of(ev.physical_key);
        let scan = ev.physical_key.to_scancode()?;
        let mut out = ev.clone();
        out.text = crate::platform::keys::text_for(vk, scan, self.mods).map(Into::into);
        if matches!(out.logical_key, WKey::Character(_))
            && let Some(t) = crate::platform::keys::text_for(vk, scan, Mods { ctrl: false, ..self.mods }) {
                out.logical_key = WKey::Character(t.into());
            }
        Some(out)
    }

    /// The Control and Win key mappings of `pane`'s profile (they only reach kitty's modern mapper).
    pub(super) fn bucky_of(&self, pane: PaneId) -> keyproto::Bucky {
        self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).map(keyproto::Bucky::from_profile).unwrap_or_default()
    }

    fn focused_bucky(&self) -> keyproto::Bucky {
        self.tabs.get(self.active).map(|t| self.bucky_of(t.focused())).unwrap_or_default()
    }

    /// The focused pane's key reporting.
    pub(super) fn keyboard(&self) -> keyproto::Keyboard {
        self.tabs.get(self.active).and_then(|t| self.panes.get(&t.focused())).map(|p| p.own().keyboard()).unwrap_or_default()
    }

    pub(super) fn key_options_of(&self, pane: PaneId) -> Option<(KeyOptions, TermMode)> {
        let p = self.panes.get(&pane)?;
        let mode = *p.own().term().mode();
        let opts = self.store.get(&p.profile).map_or(KeyOptions { left_option: 2, right_option: 2, option_is_alt: true, app_keypad_allowed: false, left_changeable: true, right_changeable: false, right_unset: false }, KeyOptions::from_profile);
        let support = self.globals.bool("SupportDecsetMetaSendsEscape");
        let meta = p.own().meta_sends_escape();
        Some((KeyOptions { left_option: opts.effective(AltSide::Left, meta, support), right_option: opts.effective(AltSide::Right, meta, support), ..opts }, mode))
    }

    fn alt_sends_of(&self, pane: PaneId) -> Option<i64> {
        let (opts, _) = self.key_options_of(pane)?;
        Some(match self.alt_side {
            AltSide::Left => opts.left_option,
            AltSide::Right => opts.right_option,
        })
    }

    fn proto_event<'a>(&self, ev: &'a KeyEvent, key: &'a Key, base: Option<&'a Key>, kind: Kind, bucky: keyproto::Bucky, alt_sends: Option<i64>) -> keyproto::KeyEvent<'a> {
        let text = ev.text.as_deref().filter(|t| !t.chars().any(char::is_control));
        let mods = Mods { cmd: false, ..self.mods };
        let base = match base {
            Some(Key::Text(b)) => b.chars().next(),
            _ => None,
        };
        // Windows reports AltGr as Ctrl+Alt.
        let altgr = keyproto::is_altgr(mods, text, base);
        keyproto::KeyEvent { key, base, text, mods, kind, altgr, vk: crate::platform::keys::vk_of(ev.physical_key), sides: self.sides, bucky, alt_sends }
    }

    /// A press's bytes under the pane's protocol. None: the standard bytes.
    pub(super) fn protocol_bytes(&mut self, ev: &KeyEvent, key: &Key, base: Option<&Key>) -> Option<Vec<u8>> {
        let kb = self.keyboard();
        if kb.kitty & keyproto::ALL_AS_ESCAPES == 0 {
            self.dead_key.clear();
        }
        if kb == keyproto::Keyboard::default() {
            return None;
        }
        let pane = self.focused_id()?;
        let kind = if ev.repeat { Kind::Repeat } else { Kind::Press };
        let bucky = self.bucky_of(pane);
        let alt_sends = self.alt_sends_of(pane);
        let pev = self.proto_event(ev, key, base, kind, bucky, alt_sends);
        self.dead_key.encode_with_dead(kb, &pev)
    }

    /// Key releases and modifier keys, when the protocol reports them. True when handled.
    pub(super) fn protocol_key_event(&mut self, ev: &KeyEvent) -> bool {
        let pressed = ev.state == ElementState::Pressed;
        let synthetic_caps = matches!(ev.physical_key, winit::keyboard::PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::MacOS(255)));
        if matches!(ev.logical_key, WKey::Named(NamedKey::CapsLock)) || synthetic_caps {
            let kb = self.keyboard();
            let physical = !synthetic_caps;
            let was_locked = self.caps_lock.locked;
            let is_locked = crate::platform::keys::caps_lock_is_locked(was_locked, pressed, ev.repeat);
            let switches = crate::platform::keys::caps_lock_switches_input_source();
            let bytes = self.caps_lock.report(physical, pressed, was_locked, is_locked, switches, self.mods, self.sides, self.focused_bucky(), kb.kitty);
            let bytes = if bytes.is_none() && kb.kitty == 0 && kb.mode == KeyMode::Raw && !ev.repeat && !synthetic_caps {
                Some(keyproto::raw_modifiers(self.mods))
            } else {
                bytes
            };
            if let (Some(b), Some(id)) = (bytes, self.focused_id()) {
                self.user_write(id, &b, crate::broadcast::Write::Key);
            }
            return kb.kitty != 0;
        }
        if let Some(which) = modifier_of(ev) {
            let kb = self.keyboard();
            let kind = if !pressed { Kind::Release } else if ev.repeat { Kind::Repeat } else { Kind::Press };
            let bytes = if kb.kitty != 0 {
                keyproto::kitty_modifier(which, self.mods, self.sides, self.focused_bucky(), kind, kb.kitty)
            } else if kb.mode == KeyMode::Raw && kind != Kind::Repeat {
                Some(keyproto::raw_modifiers(after(self.mods, which, pressed)))
            } else {
                None
            };
            if let (Some(b), Some(id)) = (bytes, self.focused_id()) {
                self.user_write(id, &b, crate::broadcast::Write::Key);
            }
            return false;
        }
        if pressed {
            return false;
        }
        // Only keys that went to the program report their release; a Termurion shortcut's key
        // does not. A release whose press went to no program is a page's while a page owns the
        // keyboard (Linux): it goes on to the page, which got the press.
        let page = crate::platform::browser::handles_winit_input() && self.focused_id().is_some_and(|p| self.browser_page_owns_key(p));
        let pane = match release_route(self.sent_keys.release(ev.physical_key), page) {
            ReleaseRoute::Program(pane) => pane,
            ReleaseRoute::Page => return false,
            ReleaseRoute::Taken => return true,
        };
        let Some(kb) = self.panes.get(&pane).map(|p| p.own().keyboard()) else { return true };
        if !kb.wants_releases() {
            return true;
        }
        let base = keystroke::key_of(&ev.key_without_modifiers(), None);
        let Some(key) = keystroke::key_of(&ev.logical_key, ev.text.as_deref()).or_else(|| base.clone()) else { return true };
        let bytes = keyproto::encode(kb, &self.proto_event(ev, &key, base.as_ref(), Kind::Release, self.bucky_of(pane), self.alt_sends_of(pane)));
        if let Some(b) = bytes.filter(|b| !b.is_empty() && self.panes.contains_key(&pane)) {
            self.user_write(pane, &b, crate::broadcast::Write::KeyRelease);
        }
        true
    }
}

/// Where a non-modifier key's release goes from the key reporting step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReleaseRoute<P> {
    /// Its press went to this pane's program, which gets the release wherever the focus is now.
    Program(P),
    /// Its press went to no program and a page owns the keyboard: the page gets it.
    Page,
    /// Its press went to no program (a Termurion shortcut): nobody gets it.
    Taken,
}

/// `sent_to`: the pane whose program got the press; `page`: a page owns the keyboard now.
pub(super) fn release_route<P>(sent_to: Option<P>, page: bool) -> ReleaseRoute<P> {
    match (sent_to, page) {
        (Some(p), _) => ReleaseRoute::Program(p),
        (None, true) => ReleaseRoute::Page,
        (None, false) => ReleaseRoute::Taken,
    }
}

/// The modifier key an event is for, left or right.
fn modifier_of(ev: &KeyEvent) -> Option<Modifier> {
    let right = ev.location == KeyLocation::Right;
    Some(match (&ev.logical_key, right) {
        (WKey::Named(NamedKey::Shift), false) => Modifier::LeftShift,
        (WKey::Named(NamedKey::Shift), true) => Modifier::RightShift,
        (WKey::Named(NamedKey::Control), false) => Modifier::LeftCtrl,
        (WKey::Named(NamedKey::Control), true) => Modifier::RightCtrl,
        (WKey::Named(NamedKey::Alt), false) => Modifier::LeftAlt,
        (WKey::Named(NamedKey::Alt | NamedKey::AltGraph), _) => Modifier::RightAlt,
        (WKey::Named(NamedKey::Super | NamedKey::Meta), false) => Modifier::LeftSuper,
        (WKey::Named(NamedKey::Super | NamedKey::Meta), true) => Modifier::RightSuper,
        _ => return None,
    })
}

/// The modifiers after a modifier key goes down or up.
fn after(mut m: Mods, which: Modifier, down: bool) -> Mods {
    match which {
        Modifier::LeftShift | Modifier::RightShift => m.shift = down,
        Modifier::LeftCtrl | Modifier::RightCtrl => m.ctrl = down,
        Modifier::LeftAlt | Modifier::RightAlt => m.alt = down,
        Modifier::LeftSuper | Modifier::RightSuper => m.cmd = down,
    }
    m
}

/// Keys whose press went to a program, and which pane got it, so the release goes there.
#[derive(Default)]
pub(super) struct Held(HashMap<PhysicalKey, PaneId>);

impl Held {
    pub(super) fn press(&mut self, key: PhysicalKey, pane: PaneId) {
        self.0.insert(key, pane);
    }

    /// The pane a released key's press went to.
    pub(super) fn release(&mut self, key: PhysicalKey) -> Option<PaneId> {
        self.0.remove(&key)
    }

    /// Forgets every held key (the window lost focus, so their releases never come).
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_go_to_the_pressed_pane() {
        let a = PhysicalKey::Code(KeyCode::KeyA);
        let mut held = Held::default();
        held.press(a, 1);
        assert_eq!(held.release(a), Some(1));
        assert_eq!(held.release(a), None, "one release per press");
        held.press(a, 2);
        held.clear();
        assert_eq!(held.release(a), None, "focus loss forgets held keys");
    }

    #[test]
    fn dead_key_and_caps_lock_live_wiring_constraints() {
        let mod_rs = include_str!("mod.rs");
        let key_body = mod_rs.split("fn key(&mut self,").nth(1).and_then(|s| s.split("\n    /// Runs a key press").next()).unwrap();
        let find_idx = key_body.find("self.find_key(").unwrap();
        let dead_idx = key_body.find("Key::Dead(").unwrap();
        assert!(dead_idx > find_idx, "Key::Dead must not be swallowed before overlays/find");
        assert!(key_body[dead_idx..].contains("ALL_AS_ESCAPES"), "dead key only records when ALL_AS_ESCAPES is active");
        let focus_body = mod_rs.split("fn apply_focus(").nth(1).and_then(|s| s.split("\n    /// ").next()).unwrap();
        assert!(focus_body.contains("self.dead_key.clear()"), "apply_focus clears dead_key");
        assert!(focus_body.contains("self.unreported_focus_click = None"), "apply_focus clears unreported_focus_click");
        let pb = include_str!("keyproto_ui.rs").split("fn protocol_bytes(").nth(1).and_then(|s| s.split("\n    /// Key releases").next()).unwrap();
        assert!(pb.contains("self.dead_key.clear()"), "protocol_bytes clears dead_key when ALL_AS_ESCAPES == 0");
        let pk = include_str!("keyproto_ui.rs").split("fn protocol_key_event(").nth(1).and_then(|s| s.split("\n/// The modifier key").next()).unwrap();
        assert!(pk.contains("KeyMode::Raw"), "CapsLock handles KeyMode::Raw when kitty == 0");
    }
}
