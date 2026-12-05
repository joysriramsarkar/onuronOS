// runtime/nilauth/src/lib.rs — Client for the authd biometric & passkey service.
//
// Native Onuron applications must not read biometric hardware nodes or passkey
// secret seeds directly (AGENTS.md §6). `AuthClient` communicates with `authd`
// over the canonical framed IPC protocol (`nilprotocol`) on `/run/nilos/auth.sock`
// and distinguishes live daemon answers (`try_*`) from honest simulated fallback
// (`status()`).

use std::io::{Read, Write};
use std::path::Path;

pub use nilprotocol::{
    AuthPasskeyAssertionPayload, AuthPasskeyRegisterPayload, AuthPasskeyResultPayload,
    AuthPasskeySignPayload, AuthPasskeySummaryPayload, AuthStatusPayload, Frame, MessageType,
};

/// Socket paths `authd` may be listening on, in preference order.
pub const AUTH_SOCKET_PATHS: &[&str] = &["/run/nilos/auth.sock", "/run/onuron/auth.sock"];

/// Environment variable that overrides the `authd` socket path for testing.
pub const AUTH_SOCKET_ENV: &str = "ONURON_AUTH_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(AUTH_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    AUTH_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

/// Legacy compatibility shim preserved for callers checking `nilauth::Client::is_ready()`.
pub struct Client;

impl Client {
    pub fn is_ready() -> bool {
        true
    }
}

/// Canonical IPC client for `authd` biometric status and FIDO2/Ed25519 passkeys.
pub struct AuthClient;

impl AuthClient {
    /// True when an `authd` socket path exists on disk.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// The first `authd` socket path that exists, if any.
    pub fn socket_path() -> Option<String> {
        socket_candidates()
            .into_iter()
            .find(|p| Path::new(p).exists())
    }

    /// Authentication status from `authd`, falling back to a clearly flagged
    /// `is_simulated: true` payload when `authd` is unreachable.
    pub fn status() -> Result<AuthStatusPayload, String> {
        match Self::try_status() {
            Ok(status) => Ok(status),
            Err(_) => Ok(AuthStatusPayload::simulated()),
        }
    }

    /// Strict authentication status from `authd`. Fails when `authd` cannot be reached.
    pub fn try_status() -> Result<AuthStatusPayload, String> {
        let req = Frame::new(MessageType::AuthGetStatus, 1, Vec::new());
        let resp = Self::request_over_ipc(&req)?;
        Self::decode_status_frame(&resp)
    }

    /// Register a new Ed25519 passkey credential for `(rp_id, user_handle)` via `authd`.
    pub fn try_register_passkey(
        rp_id: &str,
        user_handle: &str,
    ) -> Result<AuthPasskeySummaryPayload, String> {
        let payload = AuthPasskeyRegisterPayload {
            rp_id: rp_id.to_string(),
            user_handle: user_handle.to_string(),
        };
        let req = Frame::with_json(MessageType::AuthPasskeyRegister, 2, &payload)
            .map_err(|e| e.to_string())?;
        let resp = Self::request_over_ipc(&req)?;
        let res = Self::decode_passkey_result(&resp)?;
        res.summary
            .ok_or_else(|| "authd omitted passkey summary in register response".to_string())
    }

    /// List enrolled passkey credential summaries (without secret material) from `authd`.
    pub fn try_list_passkeys() -> Result<Vec<AuthPasskeySummaryPayload>, String> {
        let req = Frame::new(MessageType::AuthPasskeyList, 3, Vec::new());
        let resp = Self::request_over_ipc(&req)?;
        let res = Self::decode_passkey_result(&resp)?;
        Ok(res.summaries)
    }

    /// Sign a challenge for `rp_id` using `authd`'s stored passkey credential.
    pub fn try_sign_passkey(
        rp_id: &str,
        challenge_hash: &[u8],
    ) -> Result<AuthPasskeyAssertionPayload, String> {
        let payload = AuthPasskeySignPayload {
            rp_id: rp_id.to_string(),
            challenge: challenge_hash.to_vec(),
        };
        let req = Frame::with_json(MessageType::AuthPasskeySign, 4, &payload)
            .map_err(|e| e.to_string())?;
        let resp = Self::request_over_ipc(&req)?;
        let res = Self::decode_passkey_result(&resp)?;
        res.assertion
            .ok_or_else(|| "authd omitted assertion in sign response".to_string())
    }

    /// Verify a passkey assertion against `authd`'s enrolled public key store.
    pub fn try_verify_passkey(assertion: &AuthPasskeyAssertionPayload) -> Result<bool, String> {
        let req = Frame::with_json(MessageType::AuthPasskeyVerify, 5, assertion)
            .map_err(|e| e.to_string())?;
        let resp = Self::request_over_ipc(&req)?;
        let res = Self::decode_passkey_result_allow_false(&resp)?;
        res.verified
            .ok_or_else(|| "authd omitted verified boolean in verify response".to_string())
    }

    /// Exchange one request/response frame over a connected synchronous stream.
    pub fn exchange_frame<S: Read + Write>(stream: &mut S, req: &Frame) -> Result<Frame, String> {
        nilprotocol::write_frame(stream, req).map_err(|e| e.to_string())?;
        nilprotocol::read_frame(stream).map_err(|e| e.to_string())
    }

    fn decode_status_frame(resp: &Frame) -> Result<AuthStatusPayload, String> {
        if resp.message_type == u16::from(MessageType::ErrorResponse) {
            return Err(String::from_utf8_lossy(&resp.payload).into_owned());
        }
        if resp.message_type != u16::from(MessageType::AuthStatusInfo) {
            return Err(format!(
                "unexpected authd response message type: 0x{:04x}",
                resp.message_type
            ));
        }
        resp.parse_json::<AuthStatusPayload>()
            .map_err(|e| e.to_string())
    }

    fn decode_passkey_result(resp: &Frame) -> Result<AuthPasskeyResultPayload, String> {
        let res = Self::decode_passkey_result_allow_false(resp)?;
        if !res.ok {
            return Err(res
                .error
                .unwrap_or_else(|| "authd passkey request failed".to_string()));
        }
        Ok(res)
    }

    fn decode_passkey_result_allow_false(resp: &Frame) -> Result<AuthPasskeyResultPayload, String> {
        if resp.message_type == u16::from(MessageType::ErrorResponse) {
            return Err(String::from_utf8_lossy(&resp.payload).into_owned());
        }
        if resp.message_type != u16::from(MessageType::AuthPasskeyResult) {
            return Err(format!(
                "unexpected authd response message type: 0x{:04x}",
                resp.message_type
            ));
        }
        resp.parse_json::<AuthPasskeyResultPayload>()
            .map_err(|e| e.to_string())
    }

    #[cfg(unix)]
    fn request_over_ipc(req: &Frame) -> Result<Frame, String> {
        use std::os::unix::net::UnixStream;

        let mut last_err = None;
        for sock in socket_candidates() {
            match UnixStream::connect(&sock) {
                Ok(mut stream) => return Self::exchange_frame(&mut stream, req),
                Err(e) => last_err = Some(format!("{sock}: {e}")),
            }
        }
        Err(match last_err {
            Some(detail) => format!("authd is not reachable ({detail})"),
            None => "authd is not reachable on any known socket".to_string(),
        })
    }

    #[cfg(not(unix))]
    fn request_over_ipc(_req: &Frame) -> Result<Frame, String> {
        Err("authd is not reachable: Unix domain sockets are unavailable on this host".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct MockStream {
        rx: Cursor<Vec<u8>>,
        tx: Vec<u8>,
    }

    impl Read for MockStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.rx.read(buf)
        }
    }

    impl Write for MockStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.tx.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.tx.flush()
        }
    }

    #[test]
    fn legacy_client_is_ready_remains_compatible() {
        assert!(Client::is_ready());
    }

    #[test]
    fn status_falls_back_to_simulated_when_daemon_is_absent() {
        let _guard = ENV_LOCK.lock().unwrap();
        let status = AuthClient::status().expect("status() must return simulated fallback");
        if AuthClient::try_status().is_err() {
            assert!(status.is_simulated);
            assert!(!status.hardware_detected);
        }
    }

    #[test]
    fn try_methods_return_err_when_daemon_is_absent() {
        let _guard = ENV_LOCK.lock().unwrap();
        if !AuthClient::is_daemon_active() {
            let err = AuthClient::try_status().unwrap_err();
            assert!(err.contains("authd"), "unexpected error: {err}");

            assert!(AuthClient::try_register_passkey("upi.npci.org.in", "joy@onuron").is_err());
            assert!(AuthClient::try_list_passkeys().is_err());
            assert!(AuthClient::try_sign_passkey("upi.npci.org.in", b"nonce").is_err());
            let dummy = AuthPasskeyAssertionPayload {
                credential_id: "00".into(),
                rp_id: "upi.npci.org.in".into(),
                authenticator_data: vec![1, 2],
                client_data_hash: [0u8; 32],
                signature_hex: "00".into(),
                sign_count: 1,
            };
            assert!(AuthClient::try_verify_passkey(&dummy).is_err());
        }
    }

    #[test]
    fn socket_preference_and_existence_check_agree() {
        let _guard = ENV_LOCK.lock().unwrap();
        assert_eq!(AUTH_SOCKET_PATHS[0], "/run/nilos/auth.sock");
        assert!(!socket_candidates().is_empty());
        assert_eq!(
            AuthClient::socket_path().is_some(),
            AuthClient::is_daemon_active()
        );
    }

    #[test]
    fn decode_helpers_handle_status_passkey_and_errors() {
        let status_payload = AuthStatusPayload {
            hardware_detected: true,
            enrolled_fingerprints: 1,
            enrolled_passkeys: 2,
            locked_out: false,
            is_simulated: false,
        };
        let status_frame =
            Frame::with_json(MessageType::AuthStatusInfo, 1, &status_payload).unwrap();
        let mut rx_bytes = Vec::new();
        status_frame.write_to(&mut rx_bytes).unwrap();
        let mut stream = MockStream {
            rx: Cursor::new(rx_bytes),
            tx: Vec::new(),
        };
        let req = Frame::new(MessageType::AuthGetStatus, 1, Vec::new());
        let resp = AuthClient::exchange_frame(&mut stream, &req).unwrap();
        assert_eq!(
            AuthClient::decode_status_frame(&resp).unwrap(),
            status_payload
        );

        let err_frame = Frame::new(MessageType::ErrorResponse, 2, b"locked out".to_vec());
        assert_eq!(
            AuthClient::decode_passkey_result(&err_frame).unwrap_err(),
            "locked out"
        );

        let failed_verify = Frame::with_json(
            MessageType::AuthPasskeyResult,
            3,
            &AuthPasskeyResultPayload {
                ok: false,
                summary: None,
                summaries: Vec::new(),
                assertion: None,
                verified: Some(false),
                error: Some("bad sig".into()),
            },
        )
        .unwrap();
        let parsed = AuthClient::decode_passkey_result_allow_false(&failed_verify).unwrap();
        assert_eq!(parsed.verified, Some(false));
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_roundtrip_over_env_override() {
        use std::os::unix::net::UnixListener;

        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("nilauth_sock_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("auth.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let expected = AuthStatusPayload {
            hardware_detected: false,
            enrolled_fingerprints: 1,
            enrolled_passkeys: 3,
            locked_out: false,
            is_simulated: true,
        };
        let expected_clone = expected.clone();
        let srv = std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let Ok(req) = Frame::read_from(&mut stream) else {
                return;
            };
            assert_eq!(
                MessageType::from(req.message_type),
                MessageType::AuthGetStatus
            );
            let resp =
                Frame::with_json(MessageType::AuthStatusInfo, req.request_id, &expected_clone)
                    .unwrap();
            let _ = resp.write_to(&mut stream);
        });

        std::env::set_var(AUTH_SOCKET_ENV, &sock_path);
        let got = AuthClient::try_status();
        std::env::remove_var(AUTH_SOCKET_ENV);
        let _ = srv.join();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(got.unwrap(), expected);
    }
}
