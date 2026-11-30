//! The local clock and the alert sound.

pub fn local_time() -> (u16, u16, u16, u16, u16, u16) {
    let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

pub fn beep() {
    unsafe { windows_sys::Win32::System::Diagnostics::Debug::MessageBeep(windows_sys::Win32::UI::WindowsAndMessaging::MB_OK) };
}

/// Unix seconds as local time (Windows' time zone rules, so summer time is right):
/// year, month, day, weekday (0 is Sunday), hour, minute, second. None when the time does not convert.
pub fn local_at(secs: u64) -> Option<(u16, u16, u16, u16, u16, u16, u16)> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // FILETIME counts 100 ns steps from 1601.
    let ticks = (secs + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut here: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ok = unsafe { FileTimeToSystemTime(&ft, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut here) != 0 };
    ok.then_some((here.wYear, here.wMonth, here.wDay, here.wDayOfWeek, here.wHour, here.wMinute, here.wSecond))
}

pub fn beep_error() {
    unsafe { windows_sys::Win32::System::Diagnostics::Debug::MessageBeep(windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONHAND) };
}

/// This thread's kernel plus user time.
pub fn thread_cpu_time() -> std::time::Duration {
    use windows_sys::Win32::Foundation::FILETIME;
    let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut a, mut b, mut k, mut u) = (z(), z(), z(), z());
    unsafe { windows_sys::Win32::System::Threading::GetThreadTimes(windows_sys::Win32::System::Threading::GetCurrentThread(), &mut a, &mut b, &mut k, &mut u) };
    let t = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
    std::time::Duration::from_nanos((t(k) + t(u)) * 100)
}

type Local = (u16, u16, u16, u16, u16, u16, u16);

/// A local time as the SYSTEMTIME the formatting calls read.
fn systemtime(p: Local) -> windows_sys::Win32::Foundation::SYSTEMTIME {
    windows_sys::Win32::Foundation::SYSTEMTIME { wYear: p.0, wMonth: p.1, wDay: p.2, wDayOfWeek: p.3, wHour: p.4, wMinute: p.5, wSecond: p.6, wMilliseconds: 0 }
}

/// A formatting call's UTF-16 buffer as text; a call that failed (0) or gave nothing is "".
fn wide_text(buf: &[u16], n: i32) -> String {
    if n > 1 {
        String::from_utf16_lossy(&buf[..n as usize - 1])
    } else {
        String::new()
    }
}

/// The locale's short date (Windows' `DATE_SHORTDATE`) of a local date.
pub fn short_date(p: Local) -> String {
    use windows_sys::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx};
    let (st, mut buf) = (systemtime(p), [0u16; 128]);
    let n = unsafe { GetDateFormatEx(std::ptr::null(), DATE_SHORTDATE, &st, std::ptr::null(), buf.as_mut_ptr(), buf.len() as i32, std::ptr::null()) };
    wide_text(&buf, n)
}

/// The locale's time without seconds (`TIME_NOSECONDS`) of a local time.
pub fn short_time(p: Local) -> String {
    use windows_sys::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
    let (st, mut buf) = (systemtime(p), [0u16; 128]);
    let n = unsafe { GetTimeFormatEx(std::ptr::null(), TIME_NOSECONDS, &st, std::ptr::null(), buf.as_mut_ptr(), buf.len() as i32) };
    wide_text(&buf, n)
}

/// The locale's time with seconds (`GetTimeFormatEx` with no flags) of a local time.
pub fn long_time(p: Local) -> String {
    use windows_sys::Win32::Globalization::GetTimeFormatEx;
    let (st, mut buf) = (systemtime(p), [0u16; 128]);
    let n = unsafe { GetTimeFormatEx(std::ptr::null(), 0, &st, std::ptr::null(), buf.as_mut_ptr(), buf.len() as i32) };
    wide_text(&buf, n)
}

pub fn play_named(name: &str) -> Option<bool> {
    crate::taskbar_win::play_named(name)
}

/// `udatpg_getBestPattern` for `template` in the user's locale (ICU, through Windows).
pub fn best_date_pattern(template: &str) -> Option<String> {
    use windows_sys::Win32::Globalization::{U_ZERO_ERROR, udatpg_close, udatpg_getBestPattern, udatpg_open};
    let mut err = U_ZERO_ERROR;
    // A null locale is ICU's default, the user's.
    let g = unsafe { udatpg_open(std::ptr::null(), &mut err) };
    if g.is_null() || err > U_ZERO_ERROR {
        return None;
    }
    let skeleton: Vec<u16> = template.encode_utf16().collect();
    let mut buf = vec![0u16; 256];
    let n = unsafe { udatpg_getBestPattern(g, skeleton.as_ptr(), skeleton.len() as i32, buf.as_mut_ptr(), buf.len() as i32, &mut err) };
    unsafe { udatpg_close(g) };
    (err <= U_ZERO_ERROR && n > 0 && (n as usize) <= buf.len()).then(|| String::from_utf16_lossy(&buf[..n as usize]))
}

/// The zone name as `GetTimeZoneInformation` gives it (standard or daylight).
pub fn zone_name() -> String {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    /// `TIME_ZONE_ID_DAYLIGHT`.
    const DAYLIGHT: u32 = 2;
    let mut info: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    let id = unsafe { GetTimeZoneInformation(&mut info) };
    let name = if id == DAYLIGHT { &info.DaylightName } else { &info.StandardName };
    let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..end])
}
/// `GetLocalTime`, with the weekday and milliseconds.
pub fn local_now() -> (u16, u16, u16, u16, u16, u16, u16, u16) {
    let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    (t.wYear, t.wMonth, t.wDay, t.wDayOfWeek, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds)
}

/// `SystemTimeToTzSpecificLocalTime` of an instant; negative seconds convert down to what a FILETIME holds.
pub fn local_at_signed(secs: i64) -> Option<Local> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // 100 ns ticks from 1601.
    let ticks = secs.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    let ticks = u64::try_from(ticks).ok()?;
    let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe {
        if FileTimeToSystemTime(&file, &mut utc) == 0 || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0 {
            return None;
        }
    }
    Some((local.wYear, local.wMonth, local.wDay, local.wDayOfWeek, local.wHour, local.wMinute, local.wSecond))
}

/// `%WINDIR%\Media` for installed Windows bell sounds.
pub fn sound_dirs() -> Vec<std::path::PathBuf> {
    std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(|w| std::path::PathBuf::from(w).join("Media"))
        .into_iter()
        .collect()
}

/// Only `.wav` files are playable by `PlaySoundW`.
pub fn sound_extensions() -> &'static [&'static str] {
    &["wav"]
}

pub fn sound_player_note() -> Option<String> {
    None
}

fn validate_wav(path: &std::path::Path) -> Result<crate::localfs::LocalPath, String> {
    use std::io::Read;
    let ext_ok = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("wav"));
    if !ext_ok {
        return Err(format!("Bell sound is not a .wav file: {}", path.display()));
    }
    let judged = crate::localfs::LocalPath::judge(path).ok_or_else(|| "Refused bell sound path".to_string())?;
    let st = crate::localfs::stat(&judged).map_err(|e| format!("Cannot read bell sound: {e}"))?;
    if !st.is_file || st.len < 12 || st.len > crate::bell_badge::MAX_SOUND_BYTES {
        return Err(format!("Cannot play bell sound: {}", judged.path().display()));
    }
    let mut f = crate::localfs::open(&judged).map_err(|e| format!("Cannot open bell sound: {e}"))?;
    let mut hdr = [0u8; 12];
    if f.read_exact(&mut hdr).is_err() || &hdr[..4] != b"RIFF" || &hdr[8..12] != b"WAVE" {
        return Err(format!("Bell sound is not a valid WAV file: {}", judged.path().display()));
    }
    Ok(judged)
}

pub fn can_play_file(path: &std::path::Path) -> bool {
    validate_wav(path).is_ok()
}

/// Plays a judged `.wav` file asynchronously through `PlaySoundW`.
pub fn play_file(path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    let judged = validate_wav(path)?;
    let wide: Vec<u16> = judged.path().as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the PlaySoundW call (Windows copies SND_FILENAME).
    if unsafe { PlaySoundW(wide.as_ptr(), std::ptr::null_mut(), SND_FILENAME | SND_ASYNC | SND_NODEFAULT) } == 0 {
        return Err(format!("PlaySoundW failed for {}", judged.path().display()));
    }
    Ok(())
}

