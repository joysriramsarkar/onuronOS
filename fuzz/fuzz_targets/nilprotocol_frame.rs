#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;

/// The nilprotocol frame parser must never panic on arbitrary bytes:
/// every daemon reads frames from sockets, and a panic in a daemon
/// reader would be a remote DoS. Length prefixes, magic checks and
/// JSON payloads are all exercised here.
fuzz_target!(|data: &[u8]| {
    let mut cursor = Cursor::new(data);
    // One shot: parse a single frame header+payload.
    let _ = nilprotocol::Frame::read_from(&mut cursor);
    // Also walk repeatedly: concatenated frames must not panic either.
    let mut cursor = Cursor::new(data);
    for _ in 0..8 {
        match nilprotocol::Frame::read_from(&mut cursor) {
            Ok(frame) => {
                let _ = frame.parse_json::<serde_json::Value>();
                let _ = nilprotocol::MessageType::from(frame.message_type);
            }
            Err(_) => break,
        }
    }
});
