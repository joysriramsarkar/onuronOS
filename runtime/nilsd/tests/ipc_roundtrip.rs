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

    let policy = nilsd::auth::IpcPolicy::from_toml("[services.testd]\nallow_all = true\n")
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
    drop(client);

    // P1-6.2 leak check (connect/disconnect loop): after warmup, hammer the
    // server with short-lived connections -- some dropped without a frame --
    // then require the process's socket-fd count to be back at baseline.
    // Counting is deliberately socket-inode based and done in this single
    // test binary (one test fn), so parallel tests cannot skew it (the
    // AGENTS.md flock/fd lesson). A leaked accepted fd per connection would
    // show up as +30.
    #[cfg(target_os = "linux")]
    {
        fn socket_fds() -> usize {
            let mut count = 0;
            if let Ok(entries) = std::fs::read_dir("/proc/self/fd") {
                for entry in entries.flatten() {
                    if let Ok(target) = std::fs::read_link(entry.path()) {
                        if target.to_string_lossy().starts_with("socket:") {
                            count += 1;
                        }
                    }
                }
            }
            count
        }
        std::thread::sleep(Duration::from_millis(200));
        let baseline = socket_fds();
        for i in 0..30u64 {
            let mut c = UnixStream::connect(&path).expect("loop connect");
            c.set_read_timeout(Some(Duration::from_secs(5))).ok();
            if i % 3 != 0 {
                Frame::new(MessageType::Ping, i, Vec::new())
                    .write_to(&mut c)
                    .expect("loop write");
                let _ = Frame::read_from(&mut c);
            }
            // Abrupt drops every third round (no frame at all).
            drop(c);
        }
        std::thread::sleep(Duration::from_millis(300));
        let after = socket_fds();
        assert!(
            after <= baseline + 1,
            "socket fds leaked across 30 connect/disconnect cycles: baseline {baseline}, after {after}"
        );
    }

    let _ = std::fs::remove_file(&path);
}
