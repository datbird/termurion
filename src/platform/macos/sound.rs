//! macOS bell sound playback and system sound folders (`NSSound`).

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_app_kit::NSSound;
use objc2_foundation::NSString;

thread_local! {
    static ACTIVE: RefCell<Option<Retained<NSSound>>> = const { RefCell::new(None) };
}

/// The macOS sound folders, highest precedence first.
pub fn sound_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = crate::platform::unix::paths::home_dir() {
        dirs.push(home.join("Library").join("Sounds"));
    }
    dirs.push(PathBuf::from("/Library/Sounds"));
    dirs.push(PathBuf::from("/System/Library/Sounds"));
    dirs
}

/// Audio extensions accepted in the macOS Sounds folders.
pub fn sound_extensions() -> &'static [&'static str] {
    &["aiff", "aif", "wav", "m4a", "mp3", "caf", "aac", "flac", "snd", "au"]
}

fn load_sound(path: &Path) -> Result<Retained<NSSound>, String> {
    let judged = crate::localfs::LocalPath::judge(path).ok_or_else(|| "Refused bell sound path".to_string())?;
    let st = crate::localfs::stat(&judged).map_err(|e| format!("Cannot read bell sound: {e}"))?;
    if !st.is_file || st.len == 0 {
        return Err("Bell sound is not a readable audio file".to_string());
    }
    let text = judged.path().to_str().ok_or_else(|| "Bell sound path is not valid UTF-8".to_string())?;
    let ns_path = NSString::from_str(text);
    NSSound::initWithContentsOfFile_byReference(NSSound::alloc(), &ns_path, true)
        .ok_or_else(|| format!("Cannot load bell sound: {}", judged.path().display()))
}

/// Whether `path` can be decoded as audio by `NSSound`.
pub fn can_play_file(path: &Path) -> bool {
    load_sound(path).is_ok()
}

/// Plays a local audio file with `NSSound`, stopping any previous bell sound first.
pub fn play_file(path: &Path) -> Result<(), String> {
    let sound = load_sound(path)?;
    ACTIVE.with_borrow_mut(|slot| {
        if let Some(prev) = slot.take() {
            let _ = prev.stop();
        }
        if !sound.play() {
            return Err(format!("Cannot play bell sound: {}", path.display()));
        }
        *slot = Some(sound);
        Ok(())
    })
}

/// iTerm2's key click (OtherResources/keyclick.m4a).
const KEY_CLICK: &[u8] = include_bytes!("../../../resources/keyclick.m4a");

thread_local! {
    static CLICK: Option<Retained<NSSound>> = NSSound::initWithData(NSSound::alloc(), &objc2_foundation::NSData::with_bytes(KEY_CLICK));
}

/// Plays the click, from the start if it is still sounding.
pub fn play_key_click() {
    CLICK.with(|c| {
        if let Some(c) = c {
            let _ = c.stop();
            let _ = c.play();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esc_feedback_has_a_key_click_that_decodes() {
        assert!(CLICK.with(Option::is_some));
    }
}
