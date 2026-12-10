// runtime/nilclip/src/lib.rs — Typed client for the clipd system
// clipboard daemon.
//
// clipd speaks a tiny line protocol (not nilprotocol frames):
//   "SET <text>\n" → "OK\n" | "ERR <reason>\n"
//   "GET\n"        → "VALUE <text>\n" | "EMPTY\n"
//   "CLEAR\n"      → "OK\n"
//
// Follows the P0-1.4b pattern: strict `try_*` accessors fail when
// clipd is unreachable or refuses; infallible wrappers return honest
// fallbacks (`None`/`false` = "not there / not done", never a
// fabricated clipboard contents).

use std::path::Path;

/// Socket clipd listens on.
pub const CLIP_SOCKET_PATHS: &[&str] = &["/run/nilos/clip.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real clipd on a private socket. Only the address
/// changes.
pub const CLIP_SOCKET_ENV: &str = "ONURON_CLIP_SOCKET";

/// Largest clipboard payload clipd accepts, in bytes (mirrors the
/// daemon's cap; enforced client-side before the trip).
pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(CLIP_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    CLIP_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

pub struct ClipClient;

impl ClipClient {
    /// True when a clipd socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// Read the current clipboard text. `Ok(None)` means the daemon
    /// answered "empty"; `Err` means unreachable/refused. Strict.
    pub fn try_get() -> Result<Option<String>, String> {
        #[cfg(unix)]
        {
            let reply = Self::command("GET")?;
            if reply == "EMPTY" {
                return Ok(None);
            }
            if let Some(value) = reply.strip_prefix("VALUE ") {
                return Ok(Some(value.to_string()));
            }
            return Err(format!("clipd: unexpected GET reply: {reply:?}"));
        }
        #[cfg(not(unix))]
        Err("clipd socket is unavailable on this platform".into())
    }

    /// Current clipboard text, `None` when empty OR unreachable (use
    /// `try_get` when the distinction matters).
    pub fn get() -> Option<String> {
        Self::try_get().ok().flatten()
    }

    /// Set the clipboard text. Refused locally when the payload
    /// exceeds clipd's cap or contains a newline (the line protocol
    /// cannot carry one). Strict.
    pub fn try_set(text: &str) -> Result<(), String> {
        #[cfg(unix)]
        {
            if text.len() > MAX_CLIPBOARD_BYTES {
                return Err(format!(
                    "clipboard payload exceeds maximum size ({} > {})",
                    text.len(),
                    MAX_CLIPBOARD_BYTES
                ));
            }
            if text.contains('\n') {
                return Err("clipboard text must not contain a newline".into());
            }
            let reply = Self::command(&format!("SET {text}"))?;
            if reply == "OK" {
                return Ok(());
            }
            return Err(format!("clipd refused SET: {reply}"));
        }
        #[cfg(not(unix))]
        {
            let _ = text;
            Err("clipd socket is unavailable on this platform".into())
        }
    }

    /// Fire-and-forget set; `false` means nothing was stored.
    pub fn set(text: &str) -> bool {
        Self::try_set(text).is_ok()
    }

    /// Clear the clipboard. Strict.
    pub fn try_clear() -> Result<(), String> {
        #[cfg(unix)]
        {
            let reply = Self::command("CLEAR")?;
            if reply == "OK" {
                return Ok(());
            }
            return Err(format!("clipd refused CLEAR: {reply}"));
        }
        #[cfg(not(unix))]
        Err("clipd socket is unavailable on this platform".into())
    }

    /// Fire-and-forget clear; `false` means the clear did not happen.
    pub fn clear() -> bool {
        Self::try_clear().is_ok()
    }

    /// Send one line command and read clipd's one-line reply.
    #[cfg(unix)]
    fn command(cmd: &str) -> Result<String, String> {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;

        let mut last_err = String::from("clipd is not reachable on any known socket");
        for sock in socket_candidates() {
            let mut stream = match UnixStream::connect(&sock) {
                Ok(s) => {
                    // A wedged daemon must not hang the caller forever.
                    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                    let _ = s.set_write_timeout(Some(std::time::Duration::from_secs(5)));
                    s
                }
                Err(e) => {
                    last_err = format!("clipd is not reachable on {sock}: {e}");
                    continue;
                }
            };
            if let Err(e) = writeln!(stream, "{cmd}") {
                last_err = format!("clipd write on {sock} failed: {e}");
                continue;
            }
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader
                .read_line(&mut line)
                .map_err(|e| format!("clipd reply read failed: {e}"))?;
            let reply = line.trim_end_matches(['\n', '\r']).to_string();
            if let Some(err) = reply.strip_prefix("ERR ") {
                return Err(format!("clipd refused the request: {err}"));
            }
            return Ok(reply);
        }
        Err(last_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallbacks_are_honest() {
        // With no daemon (the usual test host), get() is None and
        // set() is false — never fabricated contents.
        if !ClipClient::is_daemon_active() {
            assert!(ClipClient::get().is_none());
            assert!(!ClipClient::set("hello"));
        }
    }

    #[test]
    fn try_accessors_report_absence_instead_of_faking() {
        match ClipClient::try_get() {
            Ok(_) => {}
            Err(e) => assert!(e.contains("clipd"), "unhelpful error: {e}"),
        }
        // Local refusals happen without any daemon.
        assert!(ClipClient::try_set("line1\nline2").is_err());
        assert!(ClipClient::try_set(&"x".repeat(MAX_CLIPBOARD_BYTES + 1)).is_err());
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }
}
