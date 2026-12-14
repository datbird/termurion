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
