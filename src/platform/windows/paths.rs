//! Windows folders.

/// `%USERPROFILE%` when it is not empty.
pub fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()).map(std::path::PathBuf::from)
}

/// The app's folder name under the base.
pub const APP_FOLDER: &str = "Termurion";

/// Windows has no folder prompt, so launch may sweep Downloads.
pub const SWEEP_DOWNLOADS_AT_LAUNCH: bool = true;

/// `%APPDATA%`, else the temp folder.
pub fn config_base() -> std::path::PathBuf {
    std::env::var_os("APPDATA").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// The user data base: the same folder as settings, `%APPDATA%`.
pub fn data_base() -> std::path::PathBuf {
    config_base()
}

/// `%LOCALAPPDATA%`, else the temp folder.
pub fn local_base() -> std::path::PathBuf {
    std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// The same as `local_path` here.
pub fn windows_local_path(reported: &str) -> Option<std::path::PathBuf> {
    local_path(reported)
}

/// A reported directory as a Windows path: "/C:/Users/rob" (OSC 7 URL form) or "C:\Users\rob".
/// None for a path that is not a Windows path (a remote Unix one).
pub fn local_path(reported: &str) -> Option<std::path::PathBuf> {
    let s = reported.strip_prefix('/').filter(|r| r.as_bytes().get(1) == Some(&b':')).unwrap_or(reported);
    let b = s.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| std::path::PathBuf::from(s.replace('/', "\\")))
}

/// Whether `path` is a local absolute Windows drive path (`C:\...` or `C:/...`), not a network or device path.
pub fn local_path_ok(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') && !crate::prompted::network_path(path)
}

/// System ssh_config directory on Windows (`%ProgramData%\ssh`).
pub fn system_ssh_config_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("ProgramData").filter(|v| !v.is_empty()).map(|p| std::path::PathBuf::from(p).join("ssh"))
}

/// System-wide ssh_config file paths on Windows.
pub fn system_ssh_config_files() -> Vec<std::path::PathBuf> {
    system_ssh_config_dir().into_iter().map(|d| d.join("ssh_config")).collect()
}
