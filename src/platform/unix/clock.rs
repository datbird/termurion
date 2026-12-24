//! The local clock and the alert sound.

pub fn local_time() -> (u16, u16, u16, u16, u16, u16) {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut t) };
    ((t.tm_year + 1900) as u16, (t.tm_mon + 1) as u16, t.tm_mday as u16, t.tm_hour as u16, t.tm_min as u16, t.tm_sec as u16)
}

/// `NSBeep` on macOS; on Linux the desktop's bell sound through the bell player.
pub fn beep() {
    // A test run makes no noise (`beep_in` is what the tests drive).
    if cfg!(test) {
        return;
    }
    #[cfg(target_os = "macos")]
    objc2_app_kit::NSBeep();
    #[cfg(not(target_os = "macos"))]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        // Key repeat asks far faster than a player should start.
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        {
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(100)) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if beep_in(&std::env::var_os("PATH").unwrap_or_default(), &sound_dirs()).is_err() && !LOGGED.swap(true, Ordering::Relaxed) {
            crate::dlog!("System beep is not available on Linux yet: no bell sound or no pw-play, paplay or aplay");
        }
    }
}

/// Plays the first bell sound in `dirs` that a player on `path_env` can play.
#[cfg(not(target_os = "macos"))]
fn beep_in(path_env: &std::ffi::OsStr, dirs: &[std::path::PathBuf]) -> Result<(), String> {
    let bell = dirs
        .iter()
        .flat_map(|d| ["bell.oga", "bell.ogg", "bell.wav"].map(|n| d.join(n)))
        .find(|f| can_play_file_in(f, path_env))
        .ok_or_else(|| crate::platform::Unsupported { feature: "System beep", plural: false }.to_string())?;
    play_file_in(&bell, path_env)
}

/// Unix seconds as local time: year, month, day, weekday (0 is Sunday), hour, minute, second.
/// None when the time does not convert.
pub fn local_at(secs: u64) -> Option<(u16, u16, u16, u16, u16, u16, u16)> {
    let at = libc::time_t::try_from(secs).ok()?;
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&at, &mut t) }.is_null() {
        return None;
    }
    Some(((t.tm_year + 1900) as u16, (t.tm_mon + 1) as u16, t.tm_mday as u16, t.tm_wday as u16, t.tm_hour as u16, t.tm_min as u16, t.tm_sec as u16))
}

/// No separate error sound is played yet; this is the same logged notice as `beep`.
pub fn beep_error() {
    beep()
}

/// Named sounds are Windows' (the Media folder); Unix has none, so the caller beeps instead.
pub fn play_named(_name: &str) -> Option<bool> {
    None
}

/// This thread's CPU time.
pub fn thread_cpu_time() -> std::time::Duration {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    std::time::Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

type Local = (u16, u16, u16, u16, u16, u16, u16);

/// `strftime` of a local time with `fmt` (the C locale's or the process locale's own pattern).
fn strftime(p: Local, fmt: &[u8]) -> String {
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    t.tm_year = p.0 as i32 - 1900;
    t.tm_mon = p.1 as i32 - 1;
    t.tm_mday = p.2 as i32;
    t.tm_wday = p.3 as i32;
    t.tm_hour = p.4 as i32;
    t.tm_min = p.5 as i32;
    t.tm_sec = p.6 as i32;
    let mut buf = [0u8; 128];
    let n = unsafe { libc::strftime(buf.as_mut_ptr().cast(), buf.len(), fmt.as_ptr().cast(), &t) };
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// The locale's date (`%x`).
pub fn short_date(p: Local) -> String {
    strftime(p, b"%x\0")
}

/// Hours and minutes (`%R`).
pub fn short_time(p: Local) -> String {
    strftime(p, b"%R\0")
}

/// Hours, minutes and seconds (`%T`).
pub fn long_time(p: Local) -> String {
    strftime(p, b"%T\0")
}

/// No pattern database is read on Unix yet; the template is used as written.
pub fn best_date_pattern(_template: &str) -> Option<String> {
    None
}

/// The name of this computer's time zone right now (`tm_zone`, as "CST").
pub fn zone_name() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut t) }.is_null() || t.tm_zone.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(t.tm_zone) }.to_string_lossy().into_owned()
}

/// The local time now, with its weekday and milliseconds.
pub fn local_now() -> (u16, u16, u16, u16, u16, u16, u16, u16) {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&ts.tv_sec, &mut t) };
    ((t.tm_year + 1900) as u16, (t.tm_mon + 1) as u16, t.tm_mday as u16, t.tm_wday as u16, t.tm_hour as u16, t.tm_min as u16, t.tm_sec as u16, (ts.tv_nsec / 1_000_000) as u16)
}

/// A signed Unix time as local time; None when it does not convert.
pub fn local_at_signed(secs: i64) -> Option<Local> {
    let at = libc::time_t::try_from(secs).ok()?;
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&at, &mut t) }.is_null() {
        return None;
    }
    Some(((t.tm_year + 1900) as u16, (t.tm_mon + 1) as u16, t.tm_mday as u16, t.tm_wday as u16, t.tm_hour as u16, t.tm_min as u16, t.tm_sec as u16))
}

#[cfg(target_os = "macos")]
pub fn play_file(path: &std::path::Path) -> Result<(), String> {
    super::super::macos::sound::play_file(path)
}

#[cfg(target_os = "macos")]
pub fn can_play_file(path: &std::path::Path) -> bool {
    super::super::macos::sound::can_play_file(path)
}

#[cfg(target_os = "macos")]
pub fn sound_dirs() -> Vec<std::path::PathBuf> {
    super::super::macos::sound::sound_dirs()
}

#[cfg(target_os = "macos")]
pub fn sound_extensions() -> &'static [&'static str] {
    super::super::macos::sound::sound_extensions()
}

#[cfg(target_os = "macos")]
pub fn sound_player_note() -> Option<String> {
    None
}

#[cfg(not(target_os = "macos"))]
const LINUX_PLAYERS: [&str; 3] = ["pw-play", "paplay", "aplay"];

/// Finds the first available Linux audio player (`pw-play`, `paplay`, `aplay`) on `path_env`.
#[cfg(not(target_os = "macos"))]
pub fn find_player_in(path_env: &std::ffi::OsStr) -> Option<std::path::PathBuf> {
    LINUX_PLAYERS.iter().find_map(|name| super::proc::resolve_in(name, path_env, &[]).ok().map(std::path::PathBuf::from))
}

/// Returns the Linux note when none of `pw-play`, `paplay`, `aplay` is present on `path_env`.
#[cfg(not(target_os = "macos"))]
pub fn sound_player_note_in(path_env: &std::ffi::OsStr) -> Option<String> {
    find_player_in(path_env).is_none().then(|| {
        format!("{}: no pw-play, paplay or aplay was found.", crate::platform::Unsupported { feature: "Bell sound", plural: false })
    })
}

#[cfg(not(target_os = "macos"))]
pub fn sound_player_note() -> Option<String> {
    sound_player_note_in(&std::env::var_os("PATH").unwrap_or_default())
}

#[cfg(not(target_os = "macos"))]
pub fn sound_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = super::paths::home_dir() {
        dirs.push(home.join(".local/share/sounds"));
    }
    dirs.push(std::path::PathBuf::from("/usr/share/sounds/freedesktop/stereo"));
    dirs
}

#[cfg(not(target_os = "macos"))]
fn is_aplay_only(player: Option<&std::path::Path>) -> bool {
    player.and_then(|p| p.file_name()).and_then(|n| n.to_str()) == Some("aplay")
}

/// Extensions supported by `player` on Linux (`aplay` handles WAV/AU/SND/VOC only).
#[cfg(not(target_os = "macos"))]
pub fn sound_extensions_for(player: Option<&std::path::Path>) -> &'static [&'static str] {
    if is_aplay_only(player) {
        &["wav", "au", "snd", "voc"]
    } else {
        &["oga", "ogg", "wav", "flac", "mp3", "opus", "aiff", "aif", "au", "snd", "voc"]
    }
}

#[cfg(not(target_os = "macos"))]
pub fn sound_extensions() -> &'static [&'static str] {
    let player = find_player_in(&std::env::var_os("PATH").unwrap_or_default());
    sound_extensions_for(player.as_deref())
}

#[cfg(not(target_os = "macos"))]
fn has_audio_header_for(judged: &crate::localfs::LocalPath, aplay_only: bool) -> bool {
    use std::io::Read;
    let Ok(mut f) = crate::localfs::open(judged) else { return false };
    let mut buf = [0u8; 20];
    let Ok(n) = f.read(&mut buf) else { return false };
    let b = &buf[..n];
    let basic = (b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WAVE")
        || (b.len() >= 4 && &b[..4] == b".snd")
        || (b.len() >= 19 && &b[..19] == b"Creative Voice File");
    if aplay_only {
        return basic;
    }
    basic
        || (b.len() >= 4 && matches!(&b[..4], b"OggS" | b"fLaC" | b"\x1a\x45\xdf\xa3"))
        || (b.len() >= 12 && &b[..4] == b"FORM" && matches!(&b[8..12], b"AIFF" | b"AIFC"))
        || (b.len() >= 3 && &b[..3] == b"ID3")
        || (b.len() >= 2 && b[0] == 0xFF && (b[1] & 0xE0) == 0xE0)
        || (b.len() >= 8 && &b[4..8] == b"ftyp")
}

#[cfg(not(target_os = "macos"))]
pub fn can_play_file_in(path: &std::path::Path, path_env: &std::ffi::OsStr) -> bool {
    let Some(judged) = crate::localfs::LocalPath::judge(path) else { return false };
    let Ok(st) = crate::localfs::stat(&judged) else { return false };
    let aplay_only = is_aplay_only(find_player_in(path_env).as_deref());
    st.is_file && st.len > 0 && has_audio_header_for(&judged, aplay_only)
}

#[cfg(not(target_os = "macos"))]
pub fn can_play_file(path: &std::path::Path) -> bool {
    can_play_file_in(path, &std::env::var_os("PATH").unwrap_or_default())
}

#[cfg(not(target_os = "macos"))]
fn spawn_player(player: &std::path::Path, file: &std::path::Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(player);
    cmd.arg("--").arg(file);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and detaches the audio player into its own session.
    unsafe {
        cmd.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let child = {
        let _gate = super::pty::spawn_gate();
        cmd.spawn().map_err(|e| format!("{}: {e}", player.display()))?
    };
    struct ReapOnDrop(Option<std::process::Child>);
    impl Drop for ReapOnDrop {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.wait();
            }
        }
    }
    let mut guard = ReapOnDrop(Some(child));
    if std::thread::Builder::new()
        .name("bell-reaper".into())
        .spawn(move || {
            if let Some(mut c) = guard.0.take() {
                let _ = c.wait();
            }
        })
        .is_err()
    {
        crate::dlog!("bell-reaper thread could not start");
    }
    Ok(())
}

/// Plays a judged audio file on Linux using the first available player on `path_env`.
#[cfg(not(target_os = "macos"))]
pub fn play_file_in(path: &std::path::Path, path_env: &std::ffi::OsStr) -> Result<(), String> {
    let player = find_player_in(path_env).ok_or_else(|| {
        format!("{}: no pw-play, paplay or aplay was found.", crate::platform::Unsupported { feature: "Bell sound", plural: false })
    })?;
    let judged = crate::localfs::LocalPath::judge(path).ok_or_else(|| "Refused bell sound path".to_string())?;
    let st = crate::localfs::stat(&judged).map_err(|e| format!("Cannot read bell sound: {e}"))?;
    if !st.is_file || st.len == 0 || !has_audio_header_for(&judged, is_aplay_only(Some(&player))) {
        return Err(format!("Cannot play bell sound: {}", judged.path().display()));
    }
    spawn_player(&player, judged.path())
}

#[cfg(not(target_os = "macos"))]
pub fn play_file(path: &std::path::Path) -> Result<(), String> {
    play_file_in(path, &std::env::var_os("PATH").unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn beep_uses_the_bell_player() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_tmp::TempDir::new("e7p");
        let log = dir.path().join("args");
        let player = dir.path().join("pw-play");
        std::fs::write(&player, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", log.display())).unwrap();
        std::fs::set_permissions(&player, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sounds = crate::test_tmp::TempDir::new("e7s");
        assert!(beep_in(dir.path().as_os_str(), &[sounds.path().to_path_buf()]).is_err(), "no bell sound");
        let bell = sounds.path().join("bell.oga");
        std::fs::write(&bell, b"OggS0000000000000000").unwrap();
        beep_in(dir.path().as_os_str(), &[sounds.path().to_path_buf()]).unwrap();
        let want = format!("--\n{}\n", bell.display());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::fs::read_to_string(&log).ok().as_deref() != Some(want.as_str()) {
            assert!(std::time::Instant::now() < end, "{:?}", std::fs::read_to_string(&log));
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn local_at_is_near_the_utc_day() {
        // 2026-09-24 12:00:00 UTC is that day (or the day either side) in any time zone.
        let (y, m, d, ..) = local_at(1_790_251_200).unwrap();
        assert_eq!((y, m), (2026, 9));
        assert!((23..=25).contains(&d), "{d}");
    }
}
