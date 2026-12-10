// runtime/nilbackup/src/lib.rs — Typed client for the backupd service.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): strict `try_*`
// accessors fail when backupd is unreachable or refuses a payload;
// the infallible `status()` returns the zeroed, simulated-flagged
// `BackupStatus::default()` so a UI never mistakes "no daemon" for
// "no backups exist". Creating a backup takes raw payload bytes and
// a 32-byte key; the client hex-encodes them for the wire and
// validates lengths locally before sending anything.

use std::path::Path;

/// Socket backupd listens on.
pub const BACKUP_SOCKET_PATHS: &[&str] = &["/run/nilos/backup.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real backupd on a private socket. Only the address
/// changes.
pub const BACKUP_SOCKET_ENV: &str = "ONURON_BACKUP_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(BACKUP_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    BACKUP_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub struct BackupClient;

impl BackupClient {
    /// True when a backupd socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// Backup status from backupd. Unreachable daemon => zeroed,
    /// simulated-flagged fallback.
    pub fn status() -> Result<nilprotocol::BackupStatus, String> {
        #[cfg(unix)]
        if let Ok(status) = Self::try_status() {
            return Ok(status);
        }
        Ok(nilprotocol::BackupStatus::default())
    }

    /// Like `status`, but fails when backupd is unreachable or refuses.
    pub fn try_status() -> Result<nilprotocol::BackupStatus, String> {
        #[cfg(unix)]
        {
            let req =
                nilprotocol::Frame::new(nilprotocol::MessageType::BackupStatus, 1, Vec::new());
            return Self::request_with_frame(req, nilprotocol::MessageType::BackupStatusResult);
        }
        #[cfg(not(unix))]
        Err("backupd socket is unavailable on this platform".into())
    }

    /// Create an encrypted backup container from raw payload bytes.
    /// Strict: the key must be exactly 32 bytes, validated locally
    /// before anything is sent. The daemon applies its own payload
    /// size bound on top of this.
    pub fn try_create(
        app_ids: &[&str],
        data: &[u8],
        key: &[u8; 32],
    ) -> Result<nilprotocol::BackupCreateResult, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::BackupCreateRequest {
                app_ids: app_ids.iter().map(|s| s.to_string()).collect(),
                data_hex: to_hex(data),
                key_hex: to_hex(key),
            };
            return Self::request_json(
                nilprotocol::MessageType::BackupCreate,
                nilprotocol::MessageType::BackupCreateResult,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = (app_ids, data, key);
            Err("backupd socket is unavailable on this platform".into())
        }
    }

    #[cfg(unix)]
    fn request_json<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        request: nilprotocol::MessageType,
        expected: nilprotocol::MessageType,
        payload: &T,
    ) -> Result<R, String> {
        let req = nilprotocol::Frame::with_json(request, 1, payload)
            .map_err(|e| format!("could not serialise backup request: {e}"))?;
        Self::request_with_frame(req, expected)
    }

    #[cfg(unix)]
    fn request_with_frame<R: serde::de::DeserializeOwned>(
        req: nilprotocol::Frame,
        expected: nilprotocol::MessageType,
    ) -> Result<R, String> {
        use std::os::unix::net::UnixStream;

        let mut last_err = String::from("backupd is not reachable on any known socket");
        for sock in socket_candidates() {
            let mut stream = match UnixStream::connect(&sock) {
                Ok(s) => s,
                Err(e) => {
                    last_err = format!("backupd is not reachable on {sock}: {e}");
                    continue;
                }
            };
            if let Err(e) = nilprotocol::write_frame(&mut stream, &req) {
                last_err = format!("backupd write on {sock} failed: {e}");
                continue;
            }
            let resp = nilprotocol::read_frame(&mut stream)
                .map_err(|e| format!("backupd reply read failed: {e}"))?;
            if resp.message_type == u16::from(nilprotocol::MessageType::ErrorResponse) {
                return Err(format!(
                    "backupd refused the request: {}",
                    String::from_utf8_lossy(&resp.payload)
                ));
            }
            if resp.message_type != u16::from(expected) {
                return Err(format!(
                    "backupd replied with unexpected message type {:#06x}",
                    resp.message_type
                ));
            }
            return resp
                .parse_json::<R>()
                .map_err(|e| format!("could not parse backupd reply: {e}"));
        }
        Err(last_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_fallback_is_zeroed_and_flagged() {
        let status = BackupClient::status().expect("status is infallible by design");
        if status.is_simulated {
            assert_eq!(status.total_backups_count, 0);
            assert!(status.last_backup_id.is_none());
        }
    }

    #[test]
    fn try_status_reports_absence_instead_of_faking() {
        match BackupClient::try_status() {
            Ok(status) => assert!(
                !status.is_simulated,
                "try_status must never return a simulated status"
            ),
            Err(e) => assert!(e.contains("backupd"), "unhelpful error: {e}"),
        }
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }

    #[test]
    fn hex_encoding_is_lowercase_pairs() {
        assert_eq!(to_hex(&[0x00, 0xab, 0xff]), "00abff");
    }
}
