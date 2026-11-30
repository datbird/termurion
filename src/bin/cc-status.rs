//! Claude Code's status hook for Termurion (milestone 12f), the port of iTerm2's
//! `cc-status`: reads one hook event from stdin and reports it to Termurion. A console program.

fn main() {
    #[cfg(windows)]
    termurion::dll::harden_process();
    std::process::exit(termurion::cc_status::real_main());
}
