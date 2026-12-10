// runtime/nilsr/src/lib.rs — Typed client for the nilsr screen-reader
// service.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): strict `try_*`
// accessors fail when nilsr is unreachable or refuses a payload, so a
// caller can tell "announcement delivered" apart from "no daemon";
// infallible accessors return honest fallbacks (status: zeroed,
// flagged simulated; announce: `false` = not delivered).

use std::path::Path;

/// Socket nilsr listens on.
pub const SR_SOCKET_PATHS: &[&str] = &["/run/nilos/sr.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real nilsr on a private socket. Only the address
/// changes.
pub const SR_SOCKET_ENV: &str = "ONURON_SR_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(SR_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    SR_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

pub struct SrClient;

impl SrClient {
    /// True when a nilsr socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// Queue an announcement. Returns the daemon status after queueing.
    /// Strict: fails when nilsr is unreachable or refuses.
    pub fn try_announce(
        text: &str,
        priority: Option<nilprotocol::AnnouncementPriority>,
    ) -> Result<nilprotocol::SrStatusInfo, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::SrAnnounceRequest {
                text: text.to_string(),
                priority,
            };
            return Self::request_json(
                nilprotocol::MessageType::SrAnnounce,
                nilprotocol::MessageType::SrStatusInfo,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = (text, priority);
            Err("nilsr socket is unavailable on this platform".into())
        }
    }

    /// Fire-and-forget announce; `false` means nothing was delivered.
    pub fn announce(text: &str, priority: Option<nilprotocol::AnnouncementPriority>) -> bool {
        Self::try_announce(text, priority).is_ok()
    }

    /// Report focus on an accessibility node (the daemon formats and
    /// queues the spoken description). Strict.
    pub fn try_focus(
        node: &nilprotocol::AccessibilityNode,
    ) -> Result<nilprotocol::SrStatusInfo, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::SrFocusRequest { node: node.clone() };
            return Self::request_json(
                nilprotocol::MessageType::SrFocus,
                nilprotocol::MessageType::SrStatusInfo,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = node;
            Err("nilsr socket is unavailable on this platform".into())
        }
    }

    /// Pop the next queued announcement, if any. Strict.
    pub fn try_next() -> Result<Option<nilprotocol::AnnouncementItem>, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::Frame::new(nilprotocol::MessageType::SrNext, 1, Vec::new());
            return Self::request_with_frame(req, nilprotocol::MessageType::SrAnnouncement);
        }
        #[cfg(not(unix))]
        Err("nilsr socket is unavailable on this platform".into())
    }

    /// Screen-reader status. Unreachable daemon => zeroed,
    /// simulated-flagged fallback (`enabled: false` — never claim a
    /// screen reader is on when nobody answered).
    pub fn status() -> nilprotocol::SrStatusInfo {
        #[cfg(unix)]
        if let Ok(status) = Self::try_status() {
            return status;
        }
        nilprotocol::SrStatusInfo::default()
    }

    /// Like `status`, but fails when nilsr is unreachable or refuses.
    pub fn try_status() -> Result<nilprotocol::SrStatusInfo, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::Frame::new(nilprotocol::MessageType::SrStatus, 1, Vec::new());
            return Self::request_with_frame(req, nilprotocol::MessageType::SrStatusInfo);
        }
        #[cfg(not(unix))]
        Err("nilsr socket is unavailable on this platform".into())
    }

    /// Expand emoji/icons in `text` to spoken words (daemon dictionary).
    /// Strict.
    pub fn try_expand(text: &str, lang: Option<&str>) -> Result<String, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::SrExpandRequest {
                text: text.to_string(),
                lang: lang.map(|s| s.to_string()),
            };
            let expanded: nilprotocol::SrExpandedText = Self::request_json(
                nilprotocol::MessageType::SrExpandIcons,
                nilprotocol::MessageType::SrExpandedText,
                &req,
            )?;
            return Ok(expanded.text);
        }
        #[cfg(not(unix))]
        {
            let _ = (text, lang);
            Err("nilsr socket is unavailable on this platform".into())
        }
    }

    #[cfg(unix)]
    fn request_json<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        request: nilprotocol::MessageType,
        expected: nilprotocol::MessageType,
        payload: &T,
    ) -> Result<R, String> {
        let req = nilprotocol::Frame::with_json(request, 1, payload)
            .map_err(|e| format!("could not serialise nilsr request: {e}"))?;
        Self::request_with_frame(req, expected)
    }

    #[cfg(unix)]
    fn request_with_frame<R: serde::de::DeserializeOwned>(
        req: nilprotocol::Frame,
        expected: nilprotocol::MessageType,
    ) -> Result<R, String> {
        use std::os::unix::net::UnixStream;

        let mut last_err = String::from("nilsr is not reachable on any known socket");
        for sock in socket_candidates() {
            let mut stream = match UnixStream::connect(&sock) {
                Ok(s) => s,
                Err(e) => {
                    last_err = format!("nilsr is not reachable on {sock}: {e}");
                    continue;
                }
            };
            if let Err(e) = nilprotocol::write_frame(&mut stream, &req) {
                last_err = format!("nilsr write on {sock} failed: {e}");
                continue;
            }
            let resp = nilprotocol::read_frame(&mut stream)
                .map_err(|e| format!("nilsr reply read failed: {e}"))?;
            if resp.message_type == u16::from(nilprotocol::MessageType::ErrorResponse) {
                return Err(format!(
                    "nilsr refused the request: {}",
                    String::from_utf8_lossy(&resp.payload)
                ));
            }
            if resp.message_type != u16::from(expected) {
                return Err(format!(
                    "nilsr replied with unexpected message type {:#06x}",
                    resp.message_type
                ));
            }
            return resp
                .parse_json::<R>()
                .map_err(|e| format!("could not parse nilsr reply: {e}"));
        }
        Err(last_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallbacks_are_honest() {
        let status = SrClient::status();
        if status.is_simulated {
            assert!(!status.enabled, "fallback must not claim enabled");
        }
        assert!(
            !SrClient::announce("hello", None) || !status.is_simulated,
            "announce delivered but status is simulated"
        );
    }

    #[test]
    fn try_accessors_report_absence_instead_of_faking() {
        match SrClient::try_status() {
            Ok(status) => assert!(
                !status.is_simulated,
                "try_status must never return simulated status"
            ),
            Err(e) => assert!(e.contains("nilsr"), "unhelpful error: {e}"),
        }
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }
}
