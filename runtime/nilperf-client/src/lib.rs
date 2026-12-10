// runtime/nilperf-client/src/lib.rs — Typed client for the nilperf
// launch-latency / frame-pacing profiler.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): the strict snapshot
// accessor (`try_snapshot`) fails when nilperf is unreachable; the
// infallible `snapshot()` returns the zeroed, simulated-flagged
// `SystemPerfSnapshot::default()`. Recording (launch/frame) is strict
// `try_record_*` plus bool-returning fire-and-forget wrappers for the
// shell's frame-pacing path, which must never fail a frame over IPC.

use std::path::Path;

/// Socket nilperf listens on.
pub const PERF_SOCKET_PATHS: &[&str] = &["/run/nilos/perf.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real nilperf on a private socket. Only the address
/// changes.
pub const PERF_SOCKET_ENV: &str = "ONURON_PERF_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(PERF_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    PERF_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

pub struct PerfClient;

impl PerfClient {
    /// True when a nilperf socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// Current perf snapshot from nilperf. When nilperf is unreachable
    /// the result is `SystemPerfSnapshot::default()` (zeroed, simulated).
    pub fn snapshot() -> Result<nilprotocol::SystemPerfSnapshot, String> {
        #[cfg(unix)]
        if let Some(snap) = Self::request_snapshot() {
            return Ok(snap);
        }
        Ok(nilprotocol::SystemPerfSnapshot::default())
    }

    /// Like `snapshot`, but fails when nilperf is unreachable.
    pub fn try_snapshot() -> Result<nilprotocol::SystemPerfSnapshot, String> {
        #[cfg(unix)]
        if let Some(snap) = Self::request_snapshot() {
            return Ok(snap);
        }
        Err("nilperf is not reachable on any known socket".to_string())
    }

    /// Record one app launch latency. Strict: fails when nilperf is
    /// unreachable or refuses the payload.
    pub fn try_record_launch(
        app_id: &str,
        launch_type: &str,
        latency_ms: u64,
    ) -> Result<(), String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::PerfLaunchRequest {
                app_id: app_id.to_string(),
                launch_type: launch_type.to_string(),
                latency_ms,
            };
            return Self::request_record(
                nilprotocol::MessageType::PerfRecordLaunch,
                nilprotocol::MessageType::PerfLaunchResult,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = (app_id, launch_type, latency_ms);
            Err("nilperf socket is unavailable on this platform".into())
        }
    }

    /// Fire-and-forget `try_record_launch` for hot paths (shell launch
    /// accounting must never block on IPC).
    pub fn record_launch(app_id: &str, launch_type: &str, latency_ms: u64) -> bool {
        Self::try_record_launch(app_id, launch_type, latency_ms).is_ok()
    }

    /// Record one frame duration in milliseconds. Strict: fails when
    /// nilperf is unreachable, refuses the payload, or the duration is
    /// not finite/non-negative (the daemon silently drops those, so the
    /// client refuses them loudly instead of claiming success).
    pub fn try_record_frame(frame_time_ms: f64) -> Result<(), String> {
        if !frame_time_ms.is_finite() || frame_time_ms < 0.0 {
            return Err(format!(
                "invalid frame time {frame_time_ms}: must be finite and >= 0"
            ));
        }
        #[cfg(unix)]
        {
            let req = nilprotocol::PerfFrameRequest { frame_time_ms };
            return Self::request_record(
                nilprotocol::MessageType::PerfRecordFrame,
                nilprotocol::MessageType::PerfFrameResult,
                &req,
            );
        }
        #[cfg(not(unix))]
        Err("nilperf socket is unavailable on this platform".into())
    }

    /// Fire-and-forget `try_record_frame` for the frame path.
    pub fn record_frame(frame_time_ms: f64) -> bool {
        Self::try_record_frame(frame_time_ms).is_ok()
    }

    #[cfg(unix)]
    fn request_snapshot() -> Option<nilprotocol::SystemPerfSnapshot> {
        use std::os::unix::net::UnixStream;

        use nilprotocol::{Frame, MessageType};

        // nilperf answers both PerfStatus and a generic status request
        // with the PerfSnapshot payload.
        let req = Frame::new(MessageType::PerfStatus, 1, Vec::new());
        for sock in socket_candidates() {
            let Ok(mut stream) = UnixStream::connect(&sock) else {
                continue;
            };
            if nilprotocol::write_frame(&mut stream, &req).is_err() {
                continue;
            }
            let Ok(resp) = nilprotocol::read_frame(&mut stream) else {
                continue;
            };
            if resp.message_type != u16::from(MessageType::PerfSnapshot) {
                continue;
            }
            if let Ok(snap) = resp.parse_json::<nilprotocol::SystemPerfSnapshot>() {
                return Some(snap);
            }
        }
        None
    }

    #[cfg(unix)]
    fn request_record<T: serde::Serialize>(
        request: nilprotocol::MessageType,
        expected: nilprotocol::MessageType,
        payload: &T,
    ) -> Result<(), String> {
        use std::os::unix::net::UnixStream;

        use nilprotocol::Frame;

        let req = Frame::with_json(request, 1, payload)
            .map_err(|e| format!("could not serialise perf request: {e}"))?;
        let mut last_err = String::from("nilperf is not reachable on any known socket");
        for sock in socket_candidates() {
            let mut stream = match UnixStream::connect(&sock) {
                Ok(s) => s,
                Err(e) => {
                    last_err = format!("nilperf is not reachable on {sock}: {e}");
                    continue;
                }
            };
            if let Err(e) = nilprotocol::write_frame(&mut stream, &req) {
                last_err = format!("nilperf write on {sock} failed: {e}");
                continue;
            }
            let resp = nilprotocol::read_frame(&mut stream)
                .map_err(|e| format!("nilperf reply read failed: {e}"))?;
            if resp.message_type != u16::from(expected) {
                return Err(format!(
                    "nilperf refused the record (message type {:#06x})",
                    resp.message_type
                ));
            }
            let recorded = resp
                .parse_json::<serde_json::Value>()
                .ok()
                .and_then(|v| v.get("recorded")?.as_bool())
                .unwrap_or(false);
            return if recorded {
                Ok(())
            } else {
                Err("nilperf did not confirm the record".to_string())
            };
        }
        Err(last_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_always_returns_a_payload() {
        let snap = PerfClient::snapshot().expect("snapshot is infallible by design");
        assert!(snap.frame_pacing.total_frames < u64::MAX);
    }

    #[test]
    fn default_snapshot_is_zeroed_and_flagged() {
        let d = nilprotocol::SystemPerfSnapshot::default();
        assert!(
            d.is_simulated,
            "a default snapshot must be flagged simulated"
        );
        assert_eq!(d.frame_pacing.total_frames, 0);
        assert!(d.recent_launches.is_empty());
        assert_eq!(d.timestamp_secs, 0);
    }

    #[test]
    fn try_snapshot_reports_absence_instead_of_faking() {
        match PerfClient::try_snapshot() {
            Ok(snap) => assert!(
                !snap.is_simulated,
                "try_snapshot must never return a simulated snapshot"
            ),
            Err(e) => assert!(e.contains("nilperf"), "unhelpful error: {e}"),
        }
    }

    #[test]
    fn invalid_frame_times_are_refused_locally() {
        assert!(PerfClient::try_record_frame(f64::NAN).is_err());
        assert!(PerfClient::try_record_frame(f64::INFINITY).is_err());
        assert!(PerfClient::try_record_frame(-1.0).is_err());
        assert!(!PerfClient::record_frame(-1.0));
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }
}
