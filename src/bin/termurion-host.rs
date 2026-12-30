//! The session host: runs Termurion's shells so they outlive a crashed Termurion.
#![windows_subsystem = "windows"]

fn main() {
    #[cfg(windows)]
    termurion::dll::harden_process();
    // A crash helper (`crashdump`) only waits to write its parent's dump.
    #[cfg(windows)]
    if let Some(code) = termurion::crashdump::run_as_helper() {
        std::process::exit(code);
    }
    #[cfg(windows)]
    termurion::crashdump::install();
    // `--version` and `--help` print and end: they never start a session host.
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    if let Some(p) = termurion::launch::print_exit(&args) {
        termurion::platform::util_console::write_to_caller(&termurion::launch::host_print_exit_text(p), false);
        return;
    }
    // A real session host: its crash helper starts, off this thread.
    termurion::crashdump::start_helper();
    #[cfg(windows)]
    std::process::exit(run());
    #[cfg(unix)]
    std::process::exit(run());
}

#[cfg(unix)]
fn run() -> i32 {
    use termurion::host;
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(std::path::PathBuf::from)).unwrap_or_default();
    let api = match termurion::platform::pty::load_for_app(&exe_dir) {
        Ok((api, _)) => api,
        Err(e) => {
            host::log(&format!("no pty: {e}"));
            return 1;
        }
    };
    let name = match termurion::platform::ipc::host_pipe_name() {
        Ok(n) => n,
        Err(e) => {
            host::log(&e);
            return 1;
        }
    };
    // A vanished Termurion is started again from this folder (`host_watch`).
    let app = exe_dir.join("termurion");
    let opts = host::Options { reopen: app.is_file().then_some(app), ..host::Options::default() };
    match host::run(&name, api, opts) {
        Ok(()) => 0,
        Err(e) => {
            host::log(&e);
            1
        }
    }
}

#[cfg(windows)]
fn run() -> i32 {
    use termurion::platform::pty::conpty::{self, Source};
    use termurion::host;
    termurion::platform::windows::pty::ignore_ctrl_c();
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(std::path::PathBuf::from)).unwrap_or_default();
    let api = match conpty::load(&Source::Shipped(exe_dir.clone())).or_else(|e| conpty::load(&Source::Inbox).map_err(|e2| format!("{e}; {e2}"))) {
        Ok(api) => api,
        Err(e) => {
            host::log(&format!("no ConPTY: {e}"));
            return 1;
        }
    };
    let name = match termurion::platform::ipc::host_pipe_name() {
        Ok(n) => n,
        Err(e) => {
            host::log(&e);
            return 1;
        }
    };
    // A vanished Termurion is started again from this folder (`host_watch`).
    let app = exe_dir.join("termurion.exe");
    let opts = host::Options { reopen: app.is_file().then_some(app), ..host::Options::default() };
    match host::run(&name, api, opts) {
        Ok(()) => 0,
        Err(e) => {
            host::log(&e);
            1
        }
    }
}
