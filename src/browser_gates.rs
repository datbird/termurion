//! Cross-OS browser gate scans.

#[cfg(test)]
mod tests {
    use std::path::Path;

    fn is_test_only_file(path: &Path) -> bool {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        matches!(
            name,
            "browser_gates.rs"
                | "test_windows_scan.rs"
                | "parity_audit.rs"
                | "fast_parse_tests.rs"
                | "render_pixel_tests.rs"
                | "ui_labels.rs"
                | "ssh_fixtures.rs"
                | "tmux_live.rs"
                | "resize_live.rs"
        ) || name.ends_with("_tests.rs")
    }

    fn collect_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                collect_rs(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push(p);
            }
        }
    }

    fn line_has_browser_term(line: &str) -> bool {
        let lower = line.to_ascii_lowercase();
        lower.contains("browser") || lower.contains("webview") || lower.contains("web_popover")
    }

    /// Walks `src/` outside `#[cfg(test)]` blocks/items and verifies no production line holds
    /// both `IS_WINDOWS` and a browser/webview/web_popover term.
    #[test]
    fn no_is_windows_browser_gate() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs(&root, &mut files);
        files.sort();
        let mut hits = Vec::new();
        for path in files {
            if is_test_only_file(&path) {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let mut in_test_attr = false;
            let mut test_brace_depth: usize = 0;
            let mut saw_open_brace = false;
            let mut statement = String::new();
            for (idx, line) in text.lines().enumerate() {
                let trimmed = line.trim();
                if test_brace_depth == 0 && !in_test_attr {
                    if trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(all(test,") {
                        in_test_attr = true;
                        saw_open_brace = false;
                        continue;
                    }
                } else if in_test_attr {
                    for ch in line.chars() {
                        if ch == '{' {
                            test_brace_depth += 1;
                            saw_open_brace = true;
                        } else if ch == '}' && test_brace_depth > 0 {
                            test_brace_depth -= 1;
                        }
                    }
                    if !saw_open_brace && trimmed.ends_with(';') {
                        in_test_attr = false;
                    } else if saw_open_brace && test_brace_depth == 0 {
                        in_test_attr = false;
                    }
                    continue;
                }
                // A statement split over lines is judged whole.
                let code = line.split("//").next().unwrap_or("").trim();
                statement.push_str(code);
                statement.push(' ');
                if code.is_empty() || code.ends_with([';', '{', '}', ',']) {
                    if statement.contains("IS_WINDOWS") && line_has_browser_term(&statement) {
                        hits.push(format!("{}:{}: {}", path.display(), idx + 1, statement.trim()));
                    }
                    statement.clear();
                }
            }
        }
        assert!(hits.is_empty(), "IS_WINDOWS browser gates found outside tests:\n{}", hits.join("\n"));
    }
}
