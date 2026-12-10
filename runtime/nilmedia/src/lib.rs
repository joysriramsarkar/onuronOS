// runtime/nilmedia/src/lib.rs — Typed client for the mediad media
// indexer.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): strict `try_*`
// accessors fail when mediad is unreachable or refuses a payload;
// infallible accessors return honest fallbacks (query: no items;
// stats: zeroed, flagged simulated) so a UI never mistakes "no
// daemon" for "library is empty".

use std::path::Path;

/// Socket mediad listens on.
pub const MEDIA_SOCKET_PATHS: &[&str] = &["/run/nilos/media.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real mediad on a private socket. Only the address
/// changes.
pub const MEDIA_SOCKET_ENV: &str = "ONURON_MEDIA_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(MEDIA_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    MEDIA_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

pub struct MediaClient;

impl MediaClient {
    /// True when a mediad socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// Query the media catalog. Unreachable daemon => empty result;
    /// use `try_query` when the distinction matters.
    pub fn query(
        search: Option<&str>,
        media_type: Option<nilprotocol::MediaType>,
    ) -> Result<nilprotocol::MediaQueryResult, String> {
        #[cfg(unix)]
        if let Ok(result) = Self::try_query(search, media_type) {
            return Ok(result);
        }
        Ok(nilprotocol::MediaQueryResult { items: Vec::new() })
    }

    /// Like `query`, but fails when mediad is unreachable or refuses.
    pub fn try_query(
        search: Option<&str>,
        media_type: Option<nilprotocol::MediaType>,
    ) -> Result<nilprotocol::MediaQueryResult, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::MediaQueryRequest {
                search: search.map(|s| s.to_string()),
                media_type,
            };
            return Self::request_json(
                nilprotocol::MessageType::MediaQuery,
                nilprotocol::MessageType::MediaQueryResult,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = (search, media_type);
            Err("mediad socket is unavailable on this platform".into())
        }
    }

    /// Catalog statistics from mediad. Unreachable daemon => zeroed,
    /// simulated-flagged fallback.
    pub fn stats() -> Result<nilprotocol::MediaCatalogStats, String> {
        #[cfg(unix)]
        if let Ok(stats) = Self::try_stats() {
            return Ok(stats);
        }
        Ok(nilprotocol::MediaCatalogStats::default())
    }

    /// Like `stats`, but fails when mediad is unreachable or refuses.
    pub fn try_stats() -> Result<nilprotocol::MediaCatalogStats, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::Frame::new(nilprotocol::MessageType::MediaStats, 1, Vec::new());
            return Self::request_with_frame(req, nilprotocol::MessageType::MediaStatsResult);
        }
        #[cfg(not(unix))]
        Err("mediad socket is unavailable on this platform".into())
    }

    /// Rescan `paths` (daemon defaults when `None`) and return how many
    /// items the catalog holds afterwards. Strict.
    pub fn try_rescan(paths: Option<&[&str]>) -> Result<nilprotocol::MediaRescanResult, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::MediaRescanRequest {
                paths: paths.map(|ps| ps.iter().map(|s| s.to_string()).collect()),
            };
            return Self::request_json(
                nilprotocol::MessageType::MediaRescan,
                nilprotocol::MessageType::MediaRescanResult,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = paths;
            Err("mediad socket is unavailable on this platform".into())
        }
    }

    /// Fire-and-forget `try_rescan`, returning the indexed count when
    /// the daemon answered.
    pub fn rescan(paths: Option<&[&str]>) -> Option<usize> {
        Self::try_rescan(paths).ok().map(|r| r.indexed)
    }

    #[cfg(unix)]
    fn request_json<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        request: nilprotocol::MessageType,
        expected: nilprotocol::MessageType,
        payload: &T,
    ) -> Result<R, String> {
        let req = nilprotocol::Frame::with_json(request, 1, payload)
            .map_err(|e| format!("could not serialise media request: {e}"))?;
        Self::request_with_frame(req, expected)
    }

    #[cfg(unix)]
    fn request_with_frame<R: serde::de::DeserializeOwned>(
        req: nilprotocol::Frame,
        expected: nilprotocol::MessageType,
    ) -> Result<R, String> {
        use std::os::unix::net::UnixStream;

        let mut last_err = String::from("mediad is not reachable on any known socket");
        for sock in socket_candidates() {
            let mut stream = match UnixStream::connect(&sock) {
                Ok(s) => s,
                Err(e) => {
                    last_err = format!("mediad is not reachable on {sock}: {e}");
                    continue;
                }
            };
            if let Err(e) = nilprotocol::write_frame(&mut stream, &req) {
                last_err = format!("mediad write on {sock} failed: {e}");
                continue;
            }
            let resp = nilprotocol::read_frame(&mut stream)
                .map_err(|e| format!("mediad reply read failed: {e}"))?;
            if resp.message_type == u16::from(nilprotocol::MessageType::ErrorResponse) {
                return Err(format!(
                    "mediad refused the request: {}",
                    String::from_utf8_lossy(&resp.payload)
                ));
            }
            if resp.message_type != u16::from(expected) {
                return Err(format!(
                    "mediad replied with unexpected message type {:#06x}",
                    resp.message_type
                ));
            }
            return resp
                .parse_json::<R>()
                .map_err(|e| format!("could not parse mediad reply: {e}"));
        }
        Err(last_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallbacks_are_honest() {
        let result = MediaClient::query(Some("no-such-thing"), None).unwrap();
        for item in &result.items {
            assert!(!item.file_name.is_empty(), "media item with no file name");
        }
        let stats = MediaClient::stats().unwrap();
        if stats.is_simulated {
            assert_eq!(stats.total_items, 0);
        }
    }

    #[test]
    fn try_accessors_report_absence_instead_of_faking() {
        match MediaClient::try_stats() {
            Ok(stats) => assert!(
                !stats.is_simulated,
                "try_stats must never return simulated stats"
            ),
            Err(e) => assert!(e.contains("mediad"), "unhelpful error: {e}"),
        }
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }
}
