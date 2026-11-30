//! Per-profile terminal bell sound: installed OS sound discovery, value resolution, and playability.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Profile key for the bell's sound.
pub const KEY: &str = "Bell Sound";
/// Menu entry for the OS's default alert sound.
pub const SYSTEM_ALERT_LABEL: &str = "System Alert Sound";
/// Menu entry that opens the audio file chooser.
pub const OTHER_LABEL: &str = "Other\u{2026}";
/// Title of the audio file chooser dialog.
pub const CHOOSE_TITLE: &str = "Choose the sound the bell should play.";
/// Note shown under the menu when the selected sound cannot be played.
pub const UNPLAYABLE_NOTE: &str = "This sound can\u{2019}t be played, so the bell plays the system alert sound.";

/// What a profile's `Bell Sound` value resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    System,
    File(PathBuf),
    Missing(String),
}

fn is_drive_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn is_file_spec(s: &str) -> bool {
    s.starts_with('/') || s.starts_with('\\') || s.starts_with("~/") || s.starts_with("~\\") || is_drive_path(s) || s.contains('/') || s.contains('\\')
}

/// Reads the profile's `Bell Sound` as a string, returning `""` when absent or not a string (30a3a507a).
pub fn profile_value(value: Option<&toml::Value>) -> String {
    match value {
        None => String::new(),
        Some(toml::Value::String(s)) => s.clone(),
        Some(_other) => {
            crate::dlog!("Bell sound value is not a string; using the system alert sound");
            String::new()
        }
    }
}

/// The installed sound folders for `os` ("windows", "macos", or "linux"), in precedence order.
pub fn dirs_for_os(os: &str, home: Option<&Path>, windir: Option<&Path>) -> Vec<PathBuf> {
    match os {
        "windows" => windir.map(|w| w.join("Media")).into_iter().collect(),
        "macos" => {
            let mut out = Vec::new();
            if let Some(h) = home {
                out.push(h.join("Library/Sounds"));
            }
            out.push(PathBuf::from("/Library/Sounds"));
            out.push(PathBuf::from("/System/Library/Sounds"));
            out
        }
        "linux" => {
            let mut out = Vec::new();
            if let Some(h) = home {
                out.push(h.join(".local/share/sounds"));
            }
            out.push(PathBuf::from("/usr/share/sounds/freedesktop/stereo"));
            out
        }
        _ => Vec::new(),
    }
}

/// Lists `(stem_name, path)` for audio files in `dirs` (earlier directory wins on duplicate stems).
pub fn installed_in(dirs: &[PathBuf], exts: &[&str]) -> Vec<(String, PathBuf)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        let Some(judged_dir) = crate::localfs::LocalPath::judge(dir) else { continue };
        let Ok(mut entries) = crate::localfs::entries(&judged_dir) else { continue };
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for entry in entries {
            let file_name = entry.name.to_string_lossy();
            if file_name.starts_with('.') {
                continue;
            }
            let Some(local) = entry.local() else { continue };
            let Ok(st) = crate::localfs::stat(&local) else { continue };
            if !st.is_file {
                continue;
            }
            let path = local.into_path_buf();
            let ext_ok = path.extension().and_then(|e| e.to_str()).is_some_and(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)));
            if !ext_ok {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()) else { continue };
            let name = stem.to_string();
            if seen.insert(name.clone()) {
                out.push((name, path));
            }
        }
    }
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Installed bell sounds on the running OS, sorted by display name.
pub fn installed() -> Vec<(String, PathBuf)> {
    installed_in(&crate::platform::clock::sound_dirs(), crate::platform::clock::sound_extensions())
}

/// Resolves `value` lazily: empty and non-string values return `System` immediately, explicit
/// file specs only consult `home` for `~/` expansion, and `installed` is called only for bare names.
pub fn resolve_with_lazy(value: &toml::Value, installed: &dyn Fn() -> Vec<(String, PathBuf)>, home: &dyn Fn() -> Option<PathBuf>) -> Choice {
    let Some(s) = value.as_str() else {
        crate::dlog!("Bell sound value is not a string; using the system alert sound");
        return Choice::System;
    };
    if s.is_empty() {
        return Choice::System;
    }
    if is_file_spec(s) {
        if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\"))
            && let Some(h) = home()
        {
            return Choice::File(h.join(rest));
        }
        return Choice::File(PathBuf::from(s));
    }
    let list = installed();
    if let Some((_, path)) = list.iter().find(|(n, _)| n == s).or_else(|| list.iter().find(|(n, _)| n.eq_ignore_ascii_case(s))) {
        return Choice::File(path.clone());
    }
    Choice::Missing(s.to_string())
}

/// Resolves `value` using `installed` and `home` for `~/` expansion. Non-strings and `""` resolve to `System`.
pub fn resolve_with(value: &toml::Value, installed: &[(String, PathBuf)], home: Option<&Path>) -> Choice {
    resolve_with_lazy(value, &|| installed.to_vec(), &|| home.map(Path::to_path_buf))
}

/// Resolves a stored `Bell Sound` value against the running OS's installed sounds.
pub fn resolve(value: &toml::Value) -> Choice {
    resolve_with_lazy(value, &installed, &crate::platform::paths::home_dir)
}

/// Resolves an optional profile `Bell Sound` value (`None` is `Choice::System`).
pub fn resolve_opt(value: Option<&toml::Value>) -> Choice {
    value.map_or(Choice::System, resolve)
}

/// Display title for a stored non-empty `Bell Sound` string in Settings.
pub fn display_name(stored: &str) -> String {
    if stored.is_empty() {
        return String::new();
    }
    if is_file_spec(stored) {
        return Path::new(stored).file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or(stored).to_string();
    }
    stored.to_string()
}

/// Value to store when the user picks `picked` from the file dialog: the sound's name when it is
/// the active installed sound for that name, otherwise its path.
pub fn value_for_picked(picked: &Path, installed: &[(String, PathBuf)]) -> String {
    if let Some((name, _)) = installed.iter().find(|(_, p)| p == picked) {
        return name.clone();
    }
    picked.to_string_lossy().into_owned()
}

/// Whether `value` names a sound that can currently be played.
pub fn is_playable_with(value: Option<&toml::Value>, installed: &[(String, PathBuf)], home: Option<&Path>, can_play: &dyn Fn(&Path) -> bool) -> bool {
    let stored = profile_value(value);
    if stored.is_empty() {
        return true;
    }
    match resolve_with(&toml::Value::String(stored), installed, home) {
        Choice::System => true,
        Choice::Missing(_) => false,
        Choice::File(path) => can_play(&path),
    }
}

/// Note shown under the Settings Bell Sound menu: OS player availability takes priority, else unplayable note.
pub fn row_note(value: Option<&toml::Value>, player_note: Option<&str>, installed: &[(String, PathBuf)], home: Option<&Path>, can_play: &dyn Fn(&Path) -> bool) -> Option<String> {
    if let Some(note) = player_note {
        return Some(note.to_string());
    }
    (!is_playable_with(value, installed, home, can_play)).then(|| UNPLAYABLE_NOTE.to_string())
}

/// Plays the bell sound for `value` using `play` and `system`, falling back to `system` on error.
pub fn ring_with(value: Option<&toml::Value>, installed: &[(String, PathBuf)], home: Option<&Path>, play: &dyn Fn(&Path) -> Result<(), String>, system: &dyn Fn()) {
    let choice = match value {
        Some(v) => resolve_with(v, installed, home),
        None => Choice::System,
    };
    crate::bell::ring_sound(choice, play, system);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{self, Kind};
    use crate::test_tmp::TempDir;

    fn minimal_wav() -> Vec<u8> {
        let samples = vec![0x80u8; 800];
        let mut out = Vec::with_capacity(44 + samples.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&8000u32.to_le_bytes());
        out.extend_from_slice(&8000u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        out.extend_from_slice(&samples);
        out
    }

    #[test]
    fn bell_sound_follows_iterm2() {
        let s = schema::find(KEY).expect("Bell Sound schema row");
        assert_eq!(s.tab, "Terminal");
        assert_eq!(s.section, "Notifications");
        assert_eq!(s.kind, Kind::String);
        assert_eq!(s.default, Some(toml::Value::String(String::new())));
        assert_eq!(s.label, "Bell sound:");
        assert_eq!(s.help, "The sound the terminal bell plays, or empty for the system alert sound");
        assert_eq!(s.mode.as_deref(), Some("terminal"));
        assert!(!s.macos_only);
        assert!(!s.light_dark);
        assert_eq!(SYSTEM_ALERT_LABEL, "System Alert Sound");
        assert_eq!(OTHER_LABEL, "Other\u{2026}");
        assert_eq!(CHOOSE_TITLE, "Choose the sound the bell should play.");
        assert_eq!(UNPLAYABLE_NOTE, "This sound can\u{2019}t be played, so the bell plays the system alert sound.");
    }

    #[test]
    fn a_non_string_value_is_the_system_sound() {
        for v in [
            toml::Value::Integer(5),
            toml::Value::Boolean(true),
            toml::Value::Float(1.5),
            toml::Value::Array(vec![toml::Value::String("Glass".into())]),
            toml::Value::Table(Default::default()),
            toml::Value::String(String::new()),
        ] {
            assert_eq!(resolve(&v), Choice::System, "{v:?}");
        }
        assert_eq!(profile_value(Some(&toml::Value::Integer(5))), "");
        assert_eq!(profile_value(None), "");
        assert_eq!(profile_value(Some(&toml::Value::String("Glass".into()))), "Glass");
    }

    #[test]
    fn installed_lists_each_os_folder() {
        let td = TempDir::new("bell-sounds");
        let root = td.path();

        // Windows: %WINDIR%\Media\*.wav
        let win = root.join("win");
        let win_media = win.join("Media");
        std::fs::create_dir_all(&win_media).unwrap();
        std::fs::write(win_media.join("Ding.wav"), minimal_wav()).unwrap();
        std::fs::write(win_media.join("ignore.txt"), b"hi").unwrap();
        std::fs::write(win_media.join(".hidden.wav"), minimal_wav()).unwrap();
        let win_dirs = dirs_for_os("windows", None, Some(&win));
        assert_eq!(win_dirs, vec![win_media.clone()]);
        assert_eq!(installed_in(&win_dirs, &["wav"]), vec![("Ding".to_string(), win_media.join("Ding.wav"))]);

        // macOS: ~/Library/Sounds, /Library/Sounds, /System/Library/Sounds (user overrides system)
        let mac_home = root.join("mac_home");
        let mac_user = mac_home.join("Library/Sounds");
        std::fs::create_dir_all(&mac_user).unwrap();
        std::fs::write(mac_user.join("Glass.aiff"), b"FORM").unwrap();
        let mac_sys = root.join("mac_sys");
        std::fs::create_dir_all(&mac_sys).unwrap();
        std::fs::write(mac_sys.join("Glass.aiff"), b"FORM").unwrap();
        std::fs::write(mac_sys.join("Ping.aiff"), b"FORM").unwrap();
        assert_eq!(
            dirs_for_os("macos", Some(&mac_home), None),
            vec![mac_user.clone(), PathBuf::from("/Library/Sounds"), PathBuf::from("/System/Library/Sounds")]
        );
        let mac_found = installed_in(&[mac_user.clone(), mac_sys.clone()], &["aiff", "wav"]);
        assert_eq!(
            mac_found,
            vec![("Glass".to_string(), mac_user.join("Glass.aiff")), ("Ping".to_string(), mac_sys.join("Ping.aiff"))]
        );

        // Linux: ~/.local/share/sounds and /usr/share/sounds/freedesktop/stereo
        let lin_home = root.join("lin_home");
        let lin_user = lin_home.join(".local/share/sounds");
        let lin_sys = root.join("lin_sys");
        std::fs::create_dir_all(&lin_user).unwrap();
        std::fs::create_dir_all(&lin_sys).unwrap();
        std::fs::write(lin_user.join("custom.oga"), b"OggS").unwrap();
        std::fs::write(lin_sys.join("bell.oga"), b"OggS").unwrap();
        assert_eq!(
            dirs_for_os("linux", Some(&lin_home), None),
            vec![lin_user.clone(), PathBuf::from("/usr/share/sounds/freedesktop/stereo")]
        );
        let lin_found = installed_in(&[lin_user.clone(), lin_sys.clone()], &["oga", "ogg", "wav"]);
        assert_eq!(
            lin_found,
            vec![("bell".to_string(), lin_sys.join("bell.oga")), ("custom".to_string(), lin_user.join("custom.oga"))]
        );
    }

    #[test]
    fn bell_sound_reports_no_player() {
        let td = TempDir::new("bell-no-player");
        let _fake_path = td.path().as_os_str();
        let wav = td.file("bell.wav");
        std::fs::write(&wav, minimal_wav()).unwrap();

        #[cfg(target_os = "linux")]
        {
            let expected = "Bell sound is not available on Linux yet: no pw-play, paplay or aplay was found.";
            assert_eq!(crate::platform::unix::clock::sound_player_note_in(_fake_path).as_deref(), Some(expected));
            assert_eq!(crate::platform::unix::clock::play_file_in(&wav, _fake_path).unwrap_err(), expected);
        }

        let note_text = "Bell sound is not available on Linux yet: no pw-play, paplay or aplay was found.";
        assert_eq!(
            row_note(Some(&toml::Value::String(String::new())), Some(note_text), &[], None, &|_| true).as_deref(),
            Some(note_text)
        );
        // Bell falls back to system alert sound when player fails.
        let system_called = std::cell::Cell::new(0u32);
        let v = toml::Value::String(wav.to_string_lossy().into_owned());
        ring_with(Some(&v), &[], None, &|_| Err(note_text.to_string()), &|| system_called.set(system_called.get() + 1));
        assert_eq!(system_called.get(), 1);
    }

    #[test]
    fn an_unplayable_file_falls_back() {
        let td = TempDir::new("bell-unplayable");
        let missing = td.file("missing.wav");
        let bad = td.file("bad.wav");
        std::fs::write(&bad, b"not audio").unwrap();
        let good = td.file("good.wav");
        std::fs::write(&good, minimal_wav()).unwrap();

        assert!(!crate::platform::clock::can_play_file(&missing));
        assert!(!crate::platform::clock::can_play_file(&bad));
        assert!(crate::platform::clock::can_play_file(&good));

        assert!(crate::platform::clock::play_file(&missing).is_err());
        assert!(crate::platform::clock::play_file(&bad).is_err());

        let bad_val = toml::Value::String(bad.to_string_lossy().into_owned());
        assert_eq!(
            row_note(Some(&bad_val), None, &[], None, &crate::platform::clock::can_play_file).as_deref(),
            Some(UNPLAYABLE_NOTE)
        );

        let system_called = std::cell::Cell::new(0u32);
        ring_with(Some(&bad_val), &[], None, &crate::platform::clock::play_file, &|| system_called.set(system_called.get() + 1));
        assert_eq!(system_called.get(), 1);
    }

    #[test]
    fn bell_sound_resolves_names_tilde_and_picked_paths() {
        let installed = vec![("Ding".to_string(), PathBuf::from("/sounds/Ding.wav"))];
        assert_eq!(resolve_with(&toml::Value::String("Ding".into()), &installed, None), Choice::File(PathBuf::from("/sounds/Ding.wav")));
        assert_eq!(
            resolve_with(&toml::Value::String("~/sounds/chime.wav".into()), &installed, Some(Path::new("/home/u"))),
            Choice::File(PathBuf::from("/home/u/sounds/chime.wav"))
        );
        assert_eq!(display_name("/tmp/chime.m4a"), "chime");
        assert_eq!(display_name("Ding"), "Ding");
        assert_eq!(display_name(""), "");
        assert_eq!(value_for_picked(Path::new("/sounds/Ding.wav"), &installed), "Ding");
        assert_eq!(value_for_picked(Path::new("/other/custom.wav"), &installed), "/other/custom.wav");
    }

    #[test]
    fn unknown_bare_name_does_not_probe_cwd_and_lazy_resolve_skips_installed() {
        let scans = std::cell::Cell::new(0u32);
        let list = || {
            scans.set(scans.get() + 1);
            vec![("Ding".to_string(), PathBuf::from("/sounds/Ding.wav"))]
        };
        assert_eq!(resolve_with_lazy(&toml::Value::String(String::new()), &list, &|| None), Choice::System);
        assert_eq!(resolve_with_lazy(&toml::Value::Integer(5), &list, &|| None), Choice::System);
        assert_eq!(resolve_with_lazy(&toml::Value::String("/tmp/a.wav".into()), &list, &|| None), Choice::File(PathBuf::from("/tmp/a.wav")));
        assert_eq!(
            resolve_with_lazy(&toml::Value::String("~/a.wav".into()), &list, &|| Some(PathBuf::from("/home/u"))),
            Choice::File(PathBuf::from("/home/u/a.wav"))
        );
        assert_eq!(scans.get(), 0, "installed() must not run for empty, non-string, or explicit paths");

        assert_eq!(resolve_with_lazy(&toml::Value::String("Ding".into()), &list, &|| None), Choice::File(PathBuf::from("/sounds/Ding.wav")));
        assert_eq!(scans.get(), 1);

        // An unknown bare name matching a filename in CWD must not become Choice::File or be probed.
        let unknown = toml::Value::String("bell_in_cwd.wav".into());
        assert_eq!(resolve_with_lazy(&unknown, &Vec::new, &|| None), Choice::Missing("bell_in_cwd.wav".to_string()));
        assert!(!is_playable_with(Some(&unknown), &[], None, &|_| true));

        let system_called = std::cell::Cell::new(0u32);
        ring_with(Some(&unknown), &[], None, &|_| panic!("unknown bare name must not call play"), &|| {
            system_called.set(system_called.get() + 1)
        });
        assert_eq!(system_called.get(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn aplay_only_restricts_formats_to_aplay_supported() {
        use std::os::unix::fs::PermissionsExt;
        let td = TempDir::new("bell-aplay-only");
        let bin = td.file("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let aplay = bin.join("aplay");
        std::fs::write(&aplay, b"#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&aplay).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&aplay, perms).unwrap();

        let exts = crate::platform::unix::clock::sound_extensions_for(Some(&aplay));
        assert!(exts.contains(&"wav"));
        assert!(!exts.contains(&"oga") && !exts.contains(&"ogg") && !exts.contains(&"flac") && !exts.contains(&"mp3"));

        let wav = td.file("ok.wav");
        std::fs::write(&wav, minimal_wav()).unwrap();
        let ogg = td.file("no.oga");
        std::fs::write(&ogg, b"OggS\x00\x02").unwrap();
        let flac = td.file("no.flac");
        std::fs::write(&flac, b"fLaC\x00\x00").unwrap();
        let mp3 = td.file("no.mp3");
        std::fs::write(&mp3, b"ID3\x03\x00").unwrap();

        let path_env = bin.as_os_str();
        assert!(crate::platform::unix::clock::can_play_file_in(&wav, path_env));
        assert!(!crate::platform::unix::clock::can_play_file_in(&ogg, path_env));
        assert!(!crate::platform::unix::clock::can_play_file_in(&flac, path_env));
        assert!(!crate::platform::unix::clock::can_play_file_in(&mp3, path_env));
        assert!(crate::platform::unix::clock::play_file_in(&ogg, path_env).is_err());
    }
}
