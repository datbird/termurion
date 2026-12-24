//! A styled copy on the general pasteboard: one item with several types.

use objc2_app_kit::NSPasteboard;
use objc2_foundation::{NSData, NSString};

fn put(board: &NSPasteboard, flavors: &[(&str, Vec<u8>)]) -> bool {
    board.clearContents();
    flavors.iter().all(|(kind, data)| board.setData_forType(Some(&NSData::with_bytes(data)), &NSString::from_str(kind)))
}

/// The write gets a second try, as arboard's do: the pasteboard sometimes refuses one.
pub fn write(flavors: &[(&str, Vec<u8>)]) -> Result<(), String> {
    let board = NSPasteboard::generalPasteboard();
    if put(&board, flavors) || put(&board, flavors) { Ok(()) } else { Err("could not set the clipboard".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_styled_copy_reads_back_from_the_pasteboard() {
        // A pasteboard of our own: the person's clipboard is left alone.
        let board = NSPasteboard::pasteboardWithUniqueName();
        assert!(put(&board, &[("public.utf8-plain-text", b"a".to_vec()), ("public.rtf", b"{\\rtf1 a}".to_vec())]));
        let rtf = board.dataForType(&NSString::from_str("public.rtf")).expect("rtf");
        assert_eq!(rtf.to_vec(), b"{\\rtf1 a}");
        assert_eq!(board.stringForType(&NSString::from_str("public.utf8-plain-text")).map(|s| s.to_string()).as_deref(), Some("a"));
        // SAFETY: a pasteboard of this test's own, not used again.
        let () = unsafe { objc2::msg_send![&*board, releaseGlobally] };
    }
}
