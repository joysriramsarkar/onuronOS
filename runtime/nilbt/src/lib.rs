// runtime/nilbt/src/lib.rs — Typed client for the btd Bluetooth service.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): the strict accessor
// (`try_state`) fails when btd is unreachable so a caller never mistakes
// "no daemon" for "Bluetooth off"; the infallible `state()` returns the
// pessimistic `BtStatePayload::default()` (disabled, no adapter, flagged
// `is_simulated`) so a UI always has something honest to draw.

use std::path::Path;

/// Socket btd listens on.
pub const BT_SOCKET_PATHS: &[&str] = &["/run/nilos/bt.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real btd on a private socket. Only the address
/// changes.
pub const BT_SOCKET_ENV: &str = "ONURON_BT_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(BT_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    BT_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

pub struct BtClient;

impl BtClient {
    /// True when a btd socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// The socket this client would talk to, if one exists.
    pub fn socket_path() -> Option<String> {
        socket_candidates()
            .into_iter()
            .find(|p| Path::new(p).exists())
    }

    /// Current Bluetooth state from btd. When btd is unreachable the
    /// result is `BtStatePayload::default()` (disabled, `is_simulated`).
    pub fn state() -> Result<nilprotocol::BtStatePayload, String> {
        #[cfg(unix)]
        if let Some(state) = Self::request_over_ipc() {
            return Ok(state);
        }
        Ok(nilprotocol::BtStatePayload::default())
    }

    /// Like `state`, but fails when btd is unreachable. Used by callers
    /// that must not mistake "no daemon" for "Bluetooth is off".
    pub fn try_state() -> Result<nilprotocol::BtStatePayload, String> {
        #[cfg(unix)]
        if let Some(state) = Self::request_over_ipc() {
            return Ok(state);
        }
        Err("btd is not reachable on any known socket".to_string())
    }

    #[cfg(unix)]
    fn request_over_ipc() -> Option<nilprotocol::BtStatePayload> {
        use std::os::unix::net::UnixStream;

        use nilprotocol::{Frame, MessageType};

        let req = Frame::new(MessageType::BtGetState, 1, Vec::new());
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
            if resp.message_type != u16::from(MessageType::BtStateInfo) {
                continue;
            }
            if let Ok(state) = resp.parse_json::<nilprotocol::BtStatePayload>() {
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
        let state = BtClient::state().expect("state is infallible by design");
        if state.enabled {
            assert!(
                !state.adapter_name.is_empty(),
                "enabled adapter with no name"
            );
        }
    }

    #[test]
    fn default_state_is_pessimistic_and_flagged() {
        let d = nilprotocol::BtStatePayload::default();
        assert!(!d.enabled, "a default state must not claim Bluetooth is on");
        assert!(d.connected_devices.is_empty());
        assert!(d.is_simulated, "a default state must be flagged simulated");
    }

    #[test]
    fn try_state_reports_absence_instead_of_faking() {
        match BtClient::try_state() {
            Ok(state) => assert!(
                !state.is_simulated,
                "try_state must never return a simulated state"
            ),
            Err(e) => assert!(e.contains("btd"), "unhelpful error: {e}"),
        }
    }

    #[test]
    fn socket_path_agrees_with_the_existence_check() {
        assert_eq!(
            BtClient::socket_path().is_some(),
            BtClient::is_daemon_active()
        );
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }
}
