// runtime/nilsd/src/ipc.rs — Shared framed-IPC server helpers.
//
// Every daemon that speaks nilprotocol over a Unix socket needs the same four
// things: a JSON response frame, an error frame, peer authorization and an
// accept loop. This module owns that pattern so the daemons cannot drift (and
// so a new socket cannot accidentally skip the authorization check).
use nilprotocol::{Frame, MessageType};

/// Build a JSON response frame; serialization failure becomes an error frame.
pub fn json_frame<T: serde::Serialize>(ty: u16, request_id: u64, value: &T) -> Frame {
    Frame::with_json(ty, request_id, value).unwrap_or_else(|_| {
        Frame::new(
            MessageType::ErrorResponse,
            request_id,
            b"serialization failed".to_vec(),
        )
    })
}

/// Build an error response with a human-readable message.
pub fn error_frame(request_id: u64, message: impl Into<String>) -> Frame {
    let payload = serde_json::json!({ "error": message.into() });
    json_frame(u16::from(MessageType::ErrorResponse), request_id, &payload)
}

/// Serve `handler` on `socket_path` with the embedded IPC policy.
#[cfg(unix)]
pub fn serve<H>(service_name: &str, socket_path: &str, handler: H)
where
    H: Fn(&Frame) -> Frame + Send + Sync + 'static,
{
    let policy = crate::auth::load_default_policy();
    serve_with_policy(service_name, socket_path, &policy, handler)
}

/// Serve with an explicit policy (tests use a permissive one).
#[cfg(unix)]
pub fn serve_with_policy<H>(
    service_name: &str,
    socket_path: &str,
    policy: &crate::auth::IpcPolicy,
    handler: H,
) where
    H: Fn(&Frame) -> Frame + Send + Sync + 'static,
{
    use std::sync::Arc;

    let listener = match crate::first_listener_or_bind(socket_path) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("[{service_name}] [ FAIL ] Could not bind {socket_path}: {e}");
            return;
        }
    };
    let _ = crate::notify_ready(service_name, Some(socket_path));
    println!("[{service_name}] [  OK  ] IPC active on {socket_path}");

    let handler = Arc::new(handler);
    for stream in listener.incoming().flatten() {
        if !crate::auth::authorize_stream(policy, service_name, &stream) {
            continue;
        }
        let handler = Arc::clone(&handler);
        std::thread::spawn(move || {
            let mut sock = stream;
            while let Ok(frame) = Frame::read_from(&mut sock) {
                if handler(&frame).write_to(&mut sock).is_err() {
                    break;
                }
            }
        });
    }
}

/// Non-Unix hosts have no Unix domain sockets; keep the call sites portable.
#[cfg(not(unix))]
pub fn serve<H>(service_name: &str, _socket_path: &str, _handler: H)
where
    H: Fn(&Frame) -> Frame + Send + Sync + 'static,
{
    println!("[{service_name}] IPC inactive on non-Unix host");
}

#[cfg(not(unix))]
pub fn serve_with_policy<H>(
    service_name: &str,
    _socket_path: &str,
    _policy: &crate::auth::IpcPolicy,
    _handler: H,
) where
    H: Fn(&Frame) -> Frame + Send + Sync + 'static,
{
    println!("[{service_name}] IPC inactive on non-Unix host");
}
