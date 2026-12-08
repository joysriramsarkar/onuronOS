// runtime/nilsd/tests/ipc_roundtrip.rs — the shared server must actually speak frames.
#![cfg(unix)]

use nilprotocol::{Frame, MessageType};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[test]
fn serve_with_policy_answers_a_framed_request() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "nilsd-ipc-test-{}-{}.sock",
        std::process::id(),
        unique
    ));
    let _ = std::fs::remove_file(&path);

    let policy = nilsd::auth::IpcPolicy::from_toml(
        "[services.testd]\nallow_all = true\n",
    )
    .expect("test policy");

    let socket = path.clone();
    std::thread::spawn(move || {
        nilsd::ipc::serve_with_policy("testd", socket.to_str().unwrap(), &policy, |frame| {
            Frame::new(MessageType::Pong, frame.request_id, b"pong".to_vec())
        });
    });

    // Wait for the listener to bind.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !PathBuf::from(&path).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(path.exists(), "server never bound {}", path.display());

    let mut client = UnixStream::connect(&path).expect("connect");
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    Frame::new(MessageType::Ping, 42, Vec::new())
        .write_to(&mut client)
        .expect("write ping");
    client.flush().ok();

    let response = Frame::read_from(&mut client).expect("read pong");
    assert_eq!(response.request_id, 42);
    assert_eq!(response.message_type, u16::from(MessageType::Pong));
    assert_eq!(response.payload, b"pong");

    let _ = std::fs::remove_file(&path);
}
