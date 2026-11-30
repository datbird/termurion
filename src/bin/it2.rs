//! Standalone `it2` CLI (`it2 session add-clipping` / `it2 session archive-clippings`).

fn main() {
    #[cfg(windows)]
    termurion::dll::harden_process();
    std::process::exit(termurion::it2_session::real_main());
}
