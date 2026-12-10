// runtime/nilstore/src/lib.rs — Typed client for the nilstore
// content-addressed chunk cache.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): strict `try_*`
// accessors fail when nilstore is unreachable or refuses a payload;
// infallible accessors return honest fallbacks (stats: zeroed, flagged
// simulated; get/has: "not found" is NOT used as a fallback — see
// `get` returning `None` only via the infallible wrapper).

use std::path::Path;

/// Socket nilstore listens on.
pub const STORE_SOCKET_PATHS: &[&str] = &["/run/nilos/store.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real nilstore on a private socket. Only the address
/// changes.
pub const STORE_SOCKET_ENV: &str = "ONURON_STORE_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(STORE_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    STORE_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

/// Largest chunk nilstore accepts, in bytes (mirrors the daemon's cap;
/// enforced client-side so an oversize put fails before the trip).
pub const MAX_CHUNK_BYTES: usize = 64 * 1024;

pub struct StoreClient;

impl StoreClient {
    /// True when a nilstore socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// Store `data` as a content-addressed chunk. Strict: oversize
    /// payloads are refused locally, unreachable daemon is an error.
    pub fn try_put(data: &[u8]) -> Result<nilprotocol::StorePutResult, String> {
        #[cfg(unix)]
        {
            if data.len() > MAX_CHUNK_BYTES {
                return Err(format!(
                    "chunk exceeds {MAX_CHUNK_BYTES} bytes ({} bytes)",
                    data.len()
                ));
            }
            let req = nilprotocol::StorePutRequest {
                data_hex: encode_hex(data),
            };
            return Self::request_json(
                nilprotocol::MessageType::StorePut,
                nilprotocol::MessageType::StorePutResult,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = data;
            Err("nilstore socket is unavailable on this platform".into())
        }
    }

    /// Fetch a chunk by hash. `Ok(None)` means the daemon answered
    /// "not found"; `Err` means unreachable/refused. Strict.
    pub fn try_get(hash: &str) -> Result<Option<Vec<u8>>, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::StoreGetRequest {
                hash: hash.to_string(),
            };
            let chunk: nilprotocol::StoreChunk = Self::request_json(
                nilprotocol::MessageType::StoreGet,
                nilprotocol::MessageType::StoreChunk,
                &req,
            )?;
            if !chunk.found {
                return Ok(None);
            }
            let hex = chunk.data_hex.unwrap_or_default();
            return decode_hex(&hex)
                .map(Some)
                .ok_or_else(|| "nilstore returned non-hex chunk data".to_string());
        }
        #[cfg(not(unix))]
        {
            let _ = hash;
            Err("nilstore socket is unavailable on this platform".into())
        }
    }

    /// Fetch a chunk, `None` when absent OR unreachable (use `try_get`
    /// when the distinction matters).
    pub fn get(hash: &str) -> Option<Vec<u8>> {
        Self::try_get(hash).ok().flatten()
    }

    /// Whether the daemon holds `hash`. Strict.
    pub fn try_has(hash: &str) -> Result<bool, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::StoreGetRequest {
                hash: hash.to_string(),
            };
            let result: nilprotocol::StoreHasResult = Self::request_json(
                nilprotocol::MessageType::StoreHas,
                nilprotocol::MessageType::StoreHasResult,
                &req,
            )?;
            return Ok(result.present);
        }
        #[cfg(not(unix))]
        {
            let _ = hash;
            Err("nilstore socket is unavailable on this platform".into())
        }
    }

    /// Cached-chunk statistics. Unreachable daemon => zeroed,
    /// simulated-flagged fallback.
    pub fn stats() -> nilprotocol::StoreStats {
        #[cfg(unix)]
        if let Ok(stats) = Self::try_stats() {
            return stats;
        }
        nilprotocol::StoreStats::default()
    }

    /// Like `stats`, but fails when nilstore is unreachable or refuses.
    pub fn try_stats() -> Result<nilprotocol::StoreStats, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::Frame::new(nilprotocol::MessageType::StoreStats, 1, Vec::new());
            return Self::request_with_frame(req, nilprotocol::MessageType::StoreStatsResult);
        }
        #[cfg(not(unix))]
        Err("nilstore socket is unavailable on this platform".into())
    }

    #[cfg(unix)]
    fn request_json<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        request: nilprotocol::MessageType,
        expected: nilprotocol::MessageType,
        payload: &T,
    ) -> Result<R, String> {
        let req = nilprotocol::Frame::with_json(request, 1, payload)
            .map_err(|e| format!("could not serialise nilstore request: {e}"))?;
        Self::request_with_frame(req, expected)
    }

    #[cfg(unix)]
    fn request_with_frame<R: serde::de::DeserializeOwned>(
        req: nilprotocol::Frame,
        expected: nilprotocol::MessageType,
    ) -> Result<R, String> {
        use std::os::unix::net::UnixStream;

        let mut last_err = String::from("nilstore is not reachable on any known socket");
        for sock in socket_candidates() {
            let mut stream = match UnixStream::connect(&sock) {
                Ok(s) => s,
                Err(e) => {
                    last_err = format!("nilstore is not reachable on {sock}: {e}");
                    continue;
                }
            };
            if let Err(e) = nilprotocol::write_frame(&mut stream, &req) {
                last_err = format!("nilstore write on {sock} failed: {e}");
                continue;
            }
            let resp = nilprotocol::read_frame(&mut stream)
                .map_err(|e| format!("nilstore reply read failed: {e}"))?;
            if resp.message_type == u16::from(nilprotocol::MessageType::ErrorResponse) {
                return Err(format!(
                    "nilstore refused the request: {}",
                    String::from_utf8_lossy(&resp.payload)
                ));
            }
            if resp.message_type != u16::from(expected) {
                return Err(format!(
                    "nilstore replied with unexpected message type {:#06x}",
                    resp.message_type
                ));
            }
            return resp
                .parse_json::<R>()
                .map_err(|e| format!("could not parse nilstore reply: {e}"));
        }
        Err(last_err)
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallbacks_are_honest() {
        let stats = StoreClient::stats();
        if stats.is_simulated {
            assert_eq!(stats.cached_chunks, 0);
        }
    }

    #[test]
    fn try_accessors_report_absence_instead_of_faking() {
        match StoreClient::try_stats() {
            Ok(stats) => assert!(
                !stats.is_simulated,
                "try_stats must never return simulated stats"
            ),
            Err(e) => assert!(e.contains("nilstore"), "unhelpful error: {e}"),
        }
        // Oversize is refused locally without any daemon.
        assert!(StoreClient::try_put(&vec![0u8; MAX_CHUNK_BYTES + 1]).is_err());
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(
            decode_hex(&encode_hex(b"hello")).as_deref(),
            Some(&b"hello"[..])
        );
        assert!(decode_hex("xyz").is_none());
    }
}
