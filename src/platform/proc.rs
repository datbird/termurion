//! Process facts for the shell job, the close prompt and the console signals. Windows reads the
//! Toolhelp snapshot; Unix reads its kernel's process table (`proc_table`).

#[cfg(unix)]
use super::unix::proc as imp;
#[cfg(windows)]
use super::windows::proc as imp;

pub use imp::{children, command_for_line, command_path_settled, hide_console, prefetch_command_path, wait_for_command_path, reap, window_command_line, COMMAND_REFUSED, console_event, debug_line, descendants_now, foreground_job, has_ssh_client, orphans_of, process_alive, process_image, signal_process, start_detached, still_running, wait_for_pid, JobWatch, ProcessRunner, ScriptProcess, Sent, KILLED_CODE};
pub(crate) use imp::KillJob;

/// Asks the process `pid`, and only the one created at `created`, to end.
/// SIGTERM on Unix (through a pidfd on Linux), `TerminateProcess` on Windows (through the handle
/// the start time was checked on).
pub fn terminate(pid: u32, created: u64) -> Result<(), String> {
    if pid <= 1 || created == 0 {
        return Err(format!("process {pid} is not one to end"));
    }
    let way = crate::toolbelt_tools::signal_way(crate::toolbelt_tools::Signal::Term);
    signal_process(pid, Some(created), way, Default::default()).map(drop)
}

/// The file name of the program `pid` runs, or None when it is gone or off limits.
pub fn process_name(pid: u32) -> Option<String> {
    let image = process_image(pid)?;
    let name = std::path::Path::new(&image).file_name()?;
    Some(name.to_string_lossy().into_owned())
}
