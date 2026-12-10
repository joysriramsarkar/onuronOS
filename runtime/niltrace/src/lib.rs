// runtime/niltrace/src/lib.rs — Typed client for the niltrace
// ftrace-to-Chrome-JSON profiler daemon.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): strict `try_*`
// accessors fail when niltrace is unreachable or refuses; the
// infallible `status()` returns a zeroed, simulated-flagged fallback
// so "no daemon" is never drawn as "tracing idle".

use std::path::Path;

/// Socket niltrace listens on.
pub const TRACE_SOCKET_PATHS: &[&str] = &["/run/nilos/trace.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real niltrace on a private socket. Only the address
/// changes.
pub const TRACE_SOCKET_ENV: &str = "ONURON_TRACE_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(TRACE_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    TRACE_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

pub struct TraceClient;

impl TraceClient {
    /// True when a niltrace socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// Start a tracing session for `categories` (empty = daemon
    /// defaults). Returns the daemon status after starting. Strict.
    pub fn try_start(categories: &[&str]) -> Result<nilprotocol::TraceStatusResponse, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::TraceStartRequest {
                categories: categories.iter().map(|s| s.to_string()).collect(),
            };
            return Self::request_json(
                nilprotocol::MessageType::TraceStart,
                nilprotocol::MessageType::TraceStatus,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = categories;
            Err("niltrace socket is unavailable on this platform".into())
        }
    }

    /// Stop tracing and export the session to `out_dir` (daemon
    /// default when `None`). Returns the exported file path. Strict.
    pub fn try_stop(out_dir: Option<&str>) -> Result<nilprotocol::TraceStopResult, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::TraceStopRequest {
                out_dir: out_dir.map(|s| s.to_string()),
            };
            return Self::request_json(
                nilprotocol::MessageType::TraceStop,
                nilprotocol::MessageType::TraceStopResult,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = out_dir;
            Err("niltrace socket is unavailable on this platform".into())
        }
    }

    /// Write a userspace trace marker. Strict.
    pub fn try_mark(tag: &str) -> Result<nilprotocol::TraceMarkResult, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::TraceMarkRequest {
                tag: tag.to_string(),
            };
            return Self::request_json(
                nilprotocol::MessageType::TraceMark,
                nilprotocol::MessageType::TraceMarkResult,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = tag;
            Err("niltrace socket is unavailable on this platform".into())
        }
    }

    /// Tracing status. Unreachable daemon => zeroed, simulated-flagged
    /// fallback with `tracing_path: "none"`.
    pub fn status() -> nilprotocol::TraceStatusResponse {
        #[cfg(unix)]
        if let Ok(status) = Self::try_status() {
            return status;
        }
        nilprotocol::TraceStatusResponse::default()
    }

    /// Like `status`, but fails when niltrace is unreachable or refuses.
    pub fn try_status() -> Result<nilprotocol::TraceStatusResponse, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::Frame::new(nilprotocol::MessageType::TraceStatus, 1, Vec::new());
            return Self::request_with_frame(req, nilprotocol::MessageType::TraceStatus);
        }
        #[cfg(not(unix))]
        Err("niltrace socket is unavailable on this platform".into())
    }

    #[cfg(unix)]
    fn request_json<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        request: nilprotocol::MessageType,
        expected: nilprotocol::MessageType,
        payload: &T,
    ) -> Result<R, String> {
        let req = nilprotocol::Frame::with_json(request, 1, payload)
            .map_err(|e| format!("could not serialise niltrace request: {e}"))?;
        Self::request_with_frame(req, expected)
    }

    #[cfg(unix)]
    fn request_with_frame<R: serde::de::DeserializeOwned>(
        req: nilprotocol::Frame,
        expected: nilprotocol::MessageType,
    ) -> Result<R, String> {
        use std::os::unix::net::UnixStream;

        let mut last_err = String::from("niltrace is not reachable on any known socket");
        for sock in socket_candidates() {
            let mut stream = match UnixStream::connect(&sock) {
                Ok(s) => s,
                Err(e) => {
                    last_err = format!("niltrace is not reachable on {sock}: {e}");
                    continue;
                }
            };
            if let Err(e) = nilprotocol::write_frame(&mut stream, &req) {
                last_err = format!("niltrace write on {sock} failed: {e}");
                continue;
            }
            let resp = nilprotocol::read_frame(&mut stream)
                .map_err(|e| format!("niltrace reply read failed: {e}"))?;
            if resp.message_type == u16::from(nilprotocol::MessageType::ErrorResponse) {
                return Err(format!(
                    "niltrace refused the request: {}",
                    String::from_utf8_lossy(&resp.payload)
                ));
            }
            if resp.message_type != u16::from(expected) {
                return Err(format!(
                    "niltrace replied with unexpected message type {:#06x}",
                    resp.message_type
                ));
            }
            return resp
                .parse_json::<R>()
                .map_err(|e| format!("could not parse niltrace reply: {e}"));
        }
        Err(last_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallbacks_are_honest() {
        let status = TraceClient::status();
        if status.is_simulated {
            assert!(!status.active, "fallback must not claim tracing");
            assert_eq!(status.tracing_path, "none");
        }
    }

    #[test]
    fn try_accessors_report_absence_instead_of_faking() {
        match TraceClient::try_status() {
            Ok(status) => assert!(
                !status.is_simulated,
                "try_status must never return simulated status"
            ),
            Err(e) => assert!(e.contains("niltrace"), "unhelpful error: {e}"),
        }
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }
}
