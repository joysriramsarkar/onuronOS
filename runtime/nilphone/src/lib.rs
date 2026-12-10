// runtime/nilphone/src/lib.rs — Typed client for the telephonyd service.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): the strict accessor
// (`try_state`) fails when telephonyd is unreachable so a caller never
// mistakes "no daemon" for "no SIM"; the infallible `state()` returns the
// pessimistic `TelephonyStatePayload::default()` (no SIM, no signal,
// flagged `is_simulated`) so a UI always has something honest to draw.

use std::path::Path;

/// Socket telephonyd listens on.
pub const PHONE_SOCKET_PATHS: &[&str] = &["/run/nilos/telephony.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real telephonyd on a private socket. Only the
/// address changes.
pub const PHONE_SOCKET_ENV: &str = "ONURON_TELEPHONY_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(PHONE_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    PHONE_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

pub struct PhoneClient;

impl PhoneClient {
    /// True when a telephonyd socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// The socket this client would talk to, if one exists.
    pub fn socket_path() -> Option<String> {
        socket_candidates()
            .into_iter()
            .find(|p| Path::new(p).exists())
    }

    /// Current telephony state from telephonyd. When telephonyd is
    /// unreachable the result is `TelephonyStatePayload::default()`
    /// (no SIM, no signal, `is_simulated = true`).
    pub fn state() -> Result<nilprotocol::TelephonyStatePayload, String> {
        #[cfg(unix)]
        if let Some(state) = Self::request_over_ipc() {
            return Ok(state);
        }
        Ok(nilprotocol::TelephonyStatePayload::default())
    }

    /// Like `state`, but fails when telephonyd is unreachable. Used by
    /// callers that must not mistake "no daemon" for "no SIM".
    pub fn try_state() -> Result<nilprotocol::TelephonyStatePayload, String> {
        #[cfg(unix)]
        if let Some(state) = Self::request_over_ipc() {
            return Ok(state);
        }
        Err("telephonyd is not reachable on any known socket".to_string())
    }

    #[cfg(unix)]
    fn request_over_ipc() -> Option<nilprotocol::TelephonyStatePayload> {
        use std::os::unix::net::UnixStream;

        use nilprotocol::{Frame, MessageType};

        let req = Frame::new(MessageType::TelephonyGetState, 1, Vec::new());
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
            if resp.message_type != u16::from(MessageType::TelephonyStateInfo) {
                continue;
            }
            if let Ok(state) = resp.parse_json::<nilprotocol::TelephonyStatePayload>() {
                return Some(state);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_always_returns_a_payload() {
        let state = PhoneClient::state().expect("state is infallible by design");
        if state.sim_ready {
            assert!(
                !state.radio_state.is_empty(),
                "ready SIM with no radio state"
            );
        }
    }

    #[test]
    fn default_state_is_pessimistic_and_flagged() {
        let d = nilprotocol::TelephonyStatePayload::default();
        assert!(!d.sim_ready, "a default state must not claim a SIM");
        assert_eq!(d.signal_bars, 0);
        assert!(d.active_calls.is_empty());
        assert!(d.phone_number.is_none());
        assert!(d.is_simulated, "a default state must be flagged simulated");
    }

    #[test]
    fn try_state_reports_absence_instead_of_faking() {
        match PhoneClient::try_state() {
            Ok(state) => assert!(
                !state.is_simulated,
                "try_state must never return a simulated state"
            ),
            Err(e) => assert!(e.contains("telephonyd"), "unhelpful error: {e}"),
        }
    }

    #[test]
    fn socket_path_agrees_with_the_existence_check() {
        assert_eq!(
            PhoneClient::socket_path().is_some(),
            PhoneClient::is_daemon_active()
        );
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }
}
