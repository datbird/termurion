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
