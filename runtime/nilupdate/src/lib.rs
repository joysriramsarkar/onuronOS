// runtime/nilupdate/src/lib.rs — Typed client for the nilupd update
// service's status query.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): the strict accessor
// (`try_status`) fails when nilupd is unreachable *or refuses the peer*
// (nilupd's IPC policy is root-only by design — a status client running
// as an unprivileged user must see that denial, not a fabricated slot
// state); the infallible `status()` returns the empty, simulated-flagged
// `UpdateStatusPayload::default()` so a UI can draw an honest
// "update status unknown" instead of inventing an active slot.
//
// Only the read-only status query is exposed. Apply/rollback stay
// privileged daemon operations with no client wrapper here.

use std::path::Path;

/// Socket nilupd listens on.
pub const UPDATE_SOCKET_PATHS: &[&str] = &["/run/onuron/update.sock"];

/// Environment variable that overrides the socket path. Only the address
/// changes; nilupd's root-only IPC policy still gates the connection.
pub const UPDATE_SOCKET_ENV: &str = "ONURON_UPDATE_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(UPDATE_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    UPDATE_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

pub struct UpdateClient;

impl UpdateClient {
    /// True when a nilupd socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// The socket this client would talk to, if one exists.
    pub fn socket_path() -> Option<String> {
        socket_candidates()
            .into_iter()
            .find(|p| Path::new(p).exists())
    }

    /// Update status from nilupd. When nilupd is unreachable (or refuses
    /// this peer) the result is `UpdateStatusPayload::default()` — empty
    /// and flagged `is_simulated`.
    pub fn status() -> Result<nilprotocol::UpdateStatusPayload, String> {
        #[cfg(unix)]
        if let Some(status) = Self::request_over_ipc() {
            return Ok(status);
        }
        Ok(nilprotocol::UpdateStatusPayload::default())
    }

    /// Like `status`, but fails when nilupd is unreachable or refuses
    /// this peer. Used by callers that must not act on a guessed slot.
    pub fn try_status() -> Result<nilprotocol::UpdateStatusPayload, String> {
        #[cfg(unix)]
        if let Some(status) = Self::request_over_ipc() {
            return Ok(status);
        }
        Err("nilupd is not reachable on any known socket".to_string())
    }

    #[cfg(unix)]
    fn request_over_ipc() -> Option<nilprotocol::UpdateStatusPayload> {
        use std::os::unix::net::UnixStream;

        use nilprotocol::{Frame, MessageType};

        let req = Frame::new(MessageType::UpdateGetStatus, 1, Vec::new());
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
            if resp.message_type != u16::from(MessageType::UpdateStatusInfo) {
                continue;
            }
            if let Ok(status) = resp.parse_json::<nilprotocol::UpdateStatusPayload>() {
                return Some(status);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_always_returns_a_payload() {
        let status = UpdateClient::status().expect("status is infallible by design");
        if !status.is_simulated {
            assert!(
                !status.active_slot.is_empty(),
                "real status with no active slot"
            );
        }
    }

    #[test]
    fn default_status_claims_no_slot_and_is_flagged() {
        let d = nilprotocol::UpdateStatusPayload::default();
        assert!(d.active_slot.is_empty(), "a default must not invent a slot");
        assert!(d.slots.is_empty());
        assert!(!d.pending);
        assert!(d.is_simulated, "a default status must be flagged simulated");
    }

    #[test]
    fn try_status_reports_absence_instead_of_faking() {
        match UpdateClient::try_status() {
            Ok(status) => assert!(
                !status.is_simulated,
                "try_status must never return a simulated status"
            ),
            Err(e) => assert!(e.contains("nilupd"), "unhelpful error: {e}"),
        }
    }

    #[test]
    fn socket_path_agrees_with_the_existence_check() {
        assert_eq!(
            UpdateClient::socket_path().is_some(),
            UpdateClient::is_daemon_active()
        );
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }
}
