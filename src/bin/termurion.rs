//! The Termurion terminal.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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
    #[cfg(windows)]
    termurion::presence::set_app_user_model_id();
    termurion::app::run();
}
