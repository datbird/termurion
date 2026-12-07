//! The KeePassXC adapter executable (iTerm2's `iterm2-keepassxc-adapter`): argument 1 is the
//! subcommand, stdin the request JSON, stdout the response. All logic is in `termurion::pwm_keepassxc`.

fn main() {
    #[cfg(windows)]
    termurion::dll::harden_process();
    let args: Vec<String> = std::env::args().collect();
    let mut runner = termurion::pwm_run::ProcessRunner::new();
    let code = termurion::pwm_adapter::run_main(&args, &mut std::io::stdin().lock(), &mut std::io::stdout().lock(), termurion::pwm_keepassxc::handle, &mut runner);
    std::process::exit(code);
}
