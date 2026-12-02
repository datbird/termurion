//! The most a terminal could read from a program on a pty: spawns the command the way the app
//! does (ConPTY on Windows, a pty on Unix), takes every chunk and drops it, and prints
//! `bytes <n> secs <s> reads <r> empty <e>`. The benches run their flood writer under it, so the
//! ceiling lands in the same table as the terminals.
//! Usage: pty-ceiling [--secs N] [--exe-dir DIR] -- <command...>
//! `--exe-dir` is where Windows looks for the shipped ConPTY (default: beside this exe).
#![deny(unnameable_test_items)]

use std::time::{Duration, Instant};
use termurion::platform::pty::{self, Read};

struct Stats {
    bytes: u64,
    secs: f64,
    reads: u64,
    empty: u64,
}

/// One word of the command line, quoted so the spawner splits it back into the same word.
fn quote(w: &str) -> String {
    if cfg!(windows) {
        if w.is_empty() || w.contains([' ', '\t', '"']) { format!("\"{}\"", w.replace('"', "\\\"")) } else { w.to_string() }
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

/// Runs `words` until it exits (and its output has gone quiet) or `max` passes.
fn run(exe_dir: &std::path::Path, words: &[String], max: Duration) -> Result<Stats, String> {
    let (api, _note) = pty::load_for_app(exe_dir)?;
    let cmdline = words.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" ");
    let p = pty::spawn(&api, &cmdline, 220, 63)?;
    let t0 = Instant::now();
    let (mut bytes, mut reads, mut empty) = (0u64, 0u64, 0u64);
    // After the child ends, the pipe may still hold output: stop once it stays quiet.
    let mut quiet_since: Option<Instant> = None;
    let mut last = t0;
    loop {
        match p.try_read() {
            Read::Data(c) => {
                bytes += c.len() as u64;
                reads += 1;
                last = Instant::now();
                quiet_since = None;
                continue;
            }
            Read::Closed => break,
            Read::Empty => empty += 1,
        }
        if t0.elapsed() >= max {
            break;
        }
        if p.exit_code().is_some() {
            let q = *quiet_since.get_or_insert_with(Instant::now);
            if q.elapsed() > Duration::from_millis(500) {
                break;
            }
        }
        // Wait for the next chunk instead of spinning; a chunk found here counts as a read.
        if let Some(c) = p.read_timeout(Duration::from_millis(2)) {
            bytes += c.len() as u64;
            reads += 1;
            last = Instant::now();
            quiet_since = None;
        }
    }
    // The clock stops at the last byte, not after the quiet wait.
    let secs = (last - t0).as_secs_f64();
    p.terminate();
    Ok(Stats { bytes, secs, reads, empty })
}

fn main() {
    #[cfg(windows)]
    termurion::dll::harden_process();
    let mut args = std::env::args().skip(1);
    let mut secs = 60.0f64;
    let mut exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default();
    let mut cmd: Vec<String> = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--secs" => secs = args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--exe-dir" => exe_dir = args.next().map(Into::into).unwrap_or_else(|| usage()),
            "--" => {
                cmd = args.by_ref().collect();
            }
            _ => usage(),
        }
    }
    if cmd.is_empty() {
        usage();
    }
    match run(&exe_dir, &cmd, Duration::from_secs_f64(secs)) {
        Ok(s) => println!("bytes {} secs {:.3} reads {} empty {}", s.bytes, s.secs, s.reads, s.empty),
        Err(e) => {
            eprintln!("pty-ceiling: {e}");
            std::process::exit(1);
        }
    }
}

fn usage() -> ! {
    eprintln!("usage: pty-ceiling [--secs N] [--exe-dir DIR] -- <command...>");
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ceiling_counts_every_byte() {
        // 4 MiB of plain letters: no newline for the line discipline to expand.
        let words: Vec<String> = if cfg!(windows) {
            vec!["powershell.exe".into(), "-NoProfile".into(), "-Command".into(), "[Console]::Out.Write('A' * 4194304)".into()]
        } else {
            vec!["sh".into(), "-c".into(), "head -c 4194304 /dev/zero | tr '\\0' A".into()]
        };
        let exe = std::env::current_exe().unwrap();
        let s = run(exe.parent().unwrap(), &words, Duration::from_secs(60)).unwrap();
        if cfg!(windows) {
            // ConPTY re-renders the stream and adds its own sequences at each wrapped line, so only
            // "everything arrived, and not much more" can hold there.
            assert!(s.bytes >= 4_194_304 && s.bytes < 4_194_304 * 12 / 10, "bytes {}", s.bytes);
        } else {
            assert_eq!(s.bytes, 4_194_304);
        }
        assert!(s.reads > 0);
    }
}
