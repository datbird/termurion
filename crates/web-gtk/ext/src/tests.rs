use super::*;

#[test]
fn extension_message_over_cap_is_dropped() {
    let huge_payload = "x".repeat(70 * 1024);
    let over_cap = serde_json::json!({
        "op": "msg",
        "world": "client",
        "frame": 0,
        "main": true,
        "uri": "https://example.com/",
        "payload": huge_payload,
    })
    .to_string();
    assert!(
        decode_ext_event(over_cap.as_bytes()).is_err(),
        "70 KiB payload must be dropped"
    );

    let unknown_op = serde_json::json!({
        "op": "exec_shell",
        "frame": 0,
        "uri": "https://example.com/",
        "payload": "id",
    })
    .to_string();
    assert!(
        decode_ext_event(unknown_op.as_bytes()).is_err(),
        "unknown op must be dropped"
    );

    let extra_field = serde_json::json!({
        "op": "world_reset",
        "extra": 1,
    })
    .to_string();
    assert!(
        decode_ext_event(extra_field.as_bytes()).is_err(),
        "unknown field must be dropped"
    );

    let ok_msg = serde_json::json!({
        "op": "msg",
        "world": "client",
        "frame": 0,
        "main": true,
        "uri": "https://example.com/",
        "payload": "{\"t\":\"hello\"}",
    })
    .to_string();
    assert!(decode_ext_event(ok_msg.as_bytes()).is_ok());
}

#[test]
fn frame_table_is_bounded() {
    let mut table = BoundedFrameTable::new();
    let mut inserted = 0usize;
    for i in 0..(MAX_FRAME_KEYS + 50) {
        if table.insert(i).is_some() {
            inserted += 1;
        }
    }
    assert_eq!(inserted, MAX_FRAME_KEYS);
    assert_eq!(table.len(), MAX_FRAME_KEYS);
    assert!(table.insert(9999).is_none());
}

#[test]
fn wrap_eval_script_handles_trailing_semis_and_top_level_await() {
    assert_eq!(
        proto::wrap_eval_script("1 + 1;", true),
        "(async () => {\nreturn (\n1 + 1\n);\n})()"
    );
    assert_eq!(
        proto::wrap_eval_script("__termurionGate = Object.freeze({keys: []});", true),
        "(async () => {\nreturn (\n__termurionGate = Object.freeze({keys: []})\n);\n})()"
    );
    assert_eq!(
        proto::wrap_eval_script("await Promise.resolve(42)", true),
        "(async () => {\nreturn (\nawait Promise.resolve(42)\n);\n})()"
    );
    assert_eq!(
        proto::wrap_eval_script("await Promise.resolve(42);", true),
        "(async () => {\nreturn (\nawait Promise.resolve(42)\n);\n})()"
    );
    assert_eq!(proto::wrap_eval_script("1 + 1;", false), "1 + 1;");
}

/// A panic that leaves an `extern "C"` function aborts the web process, so every callback body
/// runs under `guard`.
#[test]
fn ext_callbacks_catch_panics() {
    assert_eq!(linux::guard(7, || 1), 1);
    assert_eq!(linux::guard(7, || panic!("boom")), 7);

    for (src, at_least) in [(include_str!("lib.rs"), 13), (include_str!("../../src/adblock.rs"), 1)] {
        let mut seen = 0;
        let mut at = 0;
        while let Some(i) = src[at..].find("extern \"C\" fn ") {
            let start = at + i + "extern \"C\" fn ".len();
            at = start;
            // A function pointer type has no name.
            if src[start..].starts_with('(') {
                continue;
            }
            let name = &src[start..start + src[start..].find('(').unwrap()];
            let open = start + src[start..].find(" {\n").expect("body");
            let first = src[open + 3..].trim_start();
            assert!(first.starts_with("guard("), "{name} must run its body under guard(");
            seen += 1;
        }
        assert!(seen >= at_least, "only {seen} callbacks found");
    }
}

#[test]
fn world_message_origins_drop_userinfo() {
    assert_eq!(proto::origin_for_world_msg("https://user:pw@a.example/x"), "");
    assert_eq!(proto::origin_for_world_msg("https://a.example/x?q"), "https://a.example");
    assert_eq!(proto::origin_for_world_msg("about:blank"), "about:blank");
}

#[test]
fn same_origin_and_classify_js_edges() {
    assert!(proto::same_origin("https://a.example/x", "https://A.example:443/y"));
    assert!(!proto::same_origin("https://a.example", "http://a.example"));
    assert!(!proto::same_origin("about:blank", "about:blank"));
    assert!(!proto::same_origin("https://u@a.example", "https://a.example"));
    assert!(proto::classify_js("  // only a comment") == proto::JsKind::Empty);
    assert!(proto::classify_js("'return; await'") == proto::JsKind::SingleExpr { has_await: false });
}

/// The page script, the list it fills and the wire all take as many as the other engines.
#[test]
fn a_frame_lists_a_bounded_number_of_resources() {
    assert!(std::hint::black_box(proto::MAX_RESOURCES_PER_FRAME) >= 100_000);
    assert!(!include_str!("lib.rs").contains("i < 1024"), "the page script has no cap of its own");
}
