// tools/nilipcprobe — OnuronOS IPC probe.
//
// One job: connect to a service socket, send a Ping frame, and require a Pong.
// It exists because "the daemon started" is not "a client can talk to it": the
// SELinux `connectto`/`accept`/`read`/`write` peer rules and the framed protocol
// are only exercised by a real request. The QEMU enforcing boot runs it against
// the confined services (`onuron.activate=`), and it is also useful by hand when
// an IPC path stops answering.
//
// Usage: nilipcprobe <socket-path>

use std::time::Duration;

fn main() -> std::process::ExitCode {
    let path = match std::env::args().nth(1) {
        Some(path) => path,
        None => {
            eprintln!("usage: nilipcprobe <socket-path>");
            return std::process::ExitCode::from(2);
        }
    };

    match probe(&path) {
        Ok(()) => {
            println!("IPC: {path} PONG");
            std::process::ExitCode::SUCCESS
        }
        Err(reason) => {
            // A failure is printed and returned, never turned into silence: the
            // boot harness looks for the PONG line.
            println!("IPC: {path} FAIL {reason}");
            std::process::ExitCode::from(1)
        }
    }
}

#[cfg(unix)]
fn probe(path: &str) -> Result<(), String> {
    use nilprotocol::{Frame, MessageType};
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(path).map_err(|e| format!("connect: {e}"))?;
    // A guest under QEMU can be slow to answer the first frame (a daemon may
    // still be finishing its own start-up work), so wait longer than a UI would.
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| format!("timeout: {e}"))?;

    Frame::new(MessageType::Ping, 1, Vec::new())
        .write_to(&mut stream)
        .map_err(|e| format!("write: {e}"))?;

    let reply = Frame::read_from(&mut stream).map_err(|e| format!("read: {e}"))?;
    match MessageType::from(reply.message_type) {
        MessageType::Pong => Ok(()),
        other => Err(format!("unexpected reply {other:?}")),
    }
}

#[cfg(not(unix))]
fn probe(_path: &str) -> Result<(), String> {
    Err("IPC probing requires a Unix target".to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nilprotocol::{Frame, MessageType};
    use std::os::unix::net::UnixListener;

    /// A server that answers Ping with Pong is what the probe must accept.
    #[test]
    fn probe_accepts_a_pong() {
        let dir = std::env::temp_dir().join(format!("nilipcprobe_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ping.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = Frame::read_from(&mut stream).unwrap();
            assert_eq!(MessageType::from(request.message_type), MessageType::Ping);
            Frame::new(MessageType::Pong, request.request_id, Vec::new())
                .write_to(&mut stream)
                .unwrap();
        });

        let result = probe(&path.to_string_lossy());
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(result.is_ok(), "probe failed: {result:?}");
    }

    /// Anything other than a Pong must fail: a probe that accepts any frame
    /// would report a broken service as healthy.
    #[test]
    fn probe_rejects_a_non_pong_reply() {
        let dir = std::env::temp_dir().join(format!("nilipcprobe_bad_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wrong.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = Frame::read_from(&mut stream).unwrap();
            Frame::new(MessageType::ErrorResponse, 1, b"no".to_vec())
                .write_to(&mut stream)
                .unwrap();
        });

        let result = probe(&path.to_string_lossy());
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(result.is_err());
    }
}
