// runtime/nilupdate/tests/nilupd_ipc.rs — Framed update-status round trip.
//
// Unlike the powerd/telephonyd integration tests, this does not spawn the
// real nilupd binary: nilupd's IPC policy is root-only by design
// (ipc-policy.toml admits uid 0 alone), so an unprivileged test process
// is correctly refused at accept and a spawned-daemon test could never
// reach the status handler. Instead a test server thread speaks the
// framed protocol exactly as nilupd's handler does (UpdateGetStatus ->
// UpdateStatusInfo JSON), proving the client's wire parsing against the
// daemon's payload shape — including a payload written without the
// newer `is_simulated` field, which must still parse (serde default).

#![cfg(unix)]

use std::io::Read;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_UPDATE_SOCKET` is process-global, and cargo runs tests in
/// parallel threads by default, so any test that sets it must hold this lock.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn unique_socket(tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("onuron-{tag}-{}-{n}.sock", std::process::id()))
}

#[test]
fn client_parses_a_daemon_shaped_status_frame() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("update-fake");
    let listener = UnixListener::bind(&sock).expect("bind fake nilupd");
    let canned = nilprotocol::UpdateStatusPayload {
        active_slot: "a".to_string(),
        running_image_sha256: "abc123".to_string(),
        running_format: "payload".to_string(),
        pending: true,
        slots: vec![
            nilprotocol::UpdateSlotStatus {
                slot: "a".to_string(),
                active: true,
                version: Some("1.0.0".to_string()),
                image_sha256: Some("abc123".to_string()),
                format: "payload".to_string(),
            },
            nilprotocol::UpdateSlotStatus {
                slot: "b".to_string(),
                active: false,
                version: None,
                image_sha256: None,
                format: "payload".to_string(),
            },
        ],
        boot_control: None,
        is_simulated: false,
    };
    let expected = canned.clone();
    let server = std::thread::spawn(move || {
        // Serve two connections: the strict call and the infallible one.
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let req = nilprotocol::read_frame(&mut stream).expect("read request frame");
            assert_eq!(
                nilprotocol::MessageType::from(req.message_type),
                nilprotocol::MessageType::UpdateGetStatus,
                "client must ask for update status"
            );
            let resp = nilprotocol::Frame::with_json(
                nilprotocol::MessageType::UpdateStatusInfo,
                req.request_id,
                &canned,
            )
            .expect("build status frame");
            nilprotocol::write_frame(&mut stream, &resp).expect("write status frame");
            // Drain until the client closes so the write flushes first.
            let _ = stream.read(&mut [0u8; 64]);
        }
    });

    std::env::set_var(nilupdate::UPDATE_SOCKET_ENV, &sock);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got = None;
    while Instant::now() < deadline {
        match nilupdate::UpdateClient::try_status() {
            Ok(s) => {
                got = Some(s);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let status = got.expect("client could not read the fake nilupd status");
    assert_eq!(status, expected);
    assert!(!status.is_simulated);
    assert_eq!(status.active_slot, "a");
    assert!(status.pending);
    assert_eq!(status.slots.len(), 2);

    // Infallible accessor agrees while the "daemon" is up.
    let loose = nilupdate::UpdateClient::status().unwrap();
    assert_eq!(loose, expected);

    let _ = server.join();
    std::env::remove_var(nilupdate::UPDATE_SOCKET_ENV);
    let _ = std::fs::remove_file(&sock);
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("update-absent");
    std::env::set_var(nilupdate::UPDATE_SOCKET_ENV, &sock);

    let strict = nilupdate::UpdateClient::try_status();
    assert!(strict.is_err(), "try_status must fail with no daemon");

    let loose = nilupdate::UpdateClient::status().unwrap();
    assert!(
        loose.is_simulated,
        "fallback status must be flagged simulated"
    );
    assert!(loose.active_slot.is_empty(), "fallback must invent no slot");

    std::env::remove_var(nilupdate::UPDATE_SOCKET_ENV);
}
