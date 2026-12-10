// runtime/nildns/src/lib.rs — Typed client for the dnsd resolver.
//
// Follows the nilpower/nilnet pattern (P0-1.4b): strict `try_*`
// accessors fail when dnsd is unreachable or refuses a payload; the
// infallible accessors return honest fallbacks (resolve: not found;
// stats: zeroed, flagged simulated) so a UI never mistakes "no daemon"
// for "name does not exist" or "cache is empty".

use std::path::Path;

/// Socket dnsd listens on.
pub const DNS_SOCKET_PATHS: &[&str] = &["/run/nilos/dns.sock"];

/// Environment variable that overrides the socket path, for integration
/// tests that start a real dnsd on a private socket. Only the address
/// changes.
pub const DNS_SOCKET_ENV: &str = "ONURON_DNS_SOCKET";

/// The socket paths to try, with an override taking precedence when set.
pub fn socket_candidates() -> Vec<String> {
    if let Ok(override_path) = std::env::var(DNS_SOCKET_ENV) {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }
    DNS_SOCKET_PATHS.iter().map(|s| s.to_string()).collect()
}

pub struct DnsClient;

impl DnsClient {
    /// True when a dnsd socket exists.
    pub fn is_daemon_active() -> bool {
        socket_candidates().iter().any(|p| Path::new(p).exists())
    }

    /// Resolve `domain` through dnsd (hosts table, then cache).
    /// Unreachable daemon => `found: false` fallback; use `try_resolve`
    /// when the distinction matters.
    pub fn resolve(domain: &str) -> Result<nilprotocol::DnsResolveResult, String> {
        #[cfg(unix)]
        if let Ok(result) = Self::try_resolve(domain) {
            return Ok(result);
        }
        Ok(nilprotocol::DnsResolveResult::default())
    }

    /// Like `resolve`, but fails when dnsd is unreachable or refuses.
    pub fn try_resolve(domain: &str) -> Result<nilprotocol::DnsResolveResult, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::DnsResolveRequest {
                domain: domain.to_string(),
            };
            return Self::request_json(
                nilprotocol::MessageType::DnsResolve,
                nilprotocol::MessageType::DnsResolveResult,
                &req,
            );
        }
        #[cfg(not(unix))]
        {
            let _ = domain;
            Err("dnsd socket is unavailable on this platform".into())
        }
    }

    /// Resolver statistics from dnsd. Unreachable daemon => zeroed,
    /// simulated-flagged fallback.
    pub fn stats() -> Result<nilprotocol::DnsResolverStats, String> {
        #[cfg(unix)]
        if let Ok(stats) = Self::try_stats() {
            return Ok(stats);
        }
        Ok(nilprotocol::DnsResolverStats::default())
    }

    /// Like `stats`, but fails when dnsd is unreachable or refuses.
    pub fn try_stats() -> Result<nilprotocol::DnsResolverStats, String> {
        #[cfg(unix)]
        {
            let req = nilprotocol::Frame::new(nilprotocol::MessageType::DnsStats, 1, Vec::new());
            return Self::request_with_frame(req, nilprotocol::MessageType::DnsStatsResult);
        }
        #[cfg(not(unix))]
        Err("dnsd socket is unavailable on this platform".into())
    }

    /// Insert a cache entry. Strict: validates the IPv4 address
    /// client-side first, then requires dnsd's confirmation.
    pub fn try_insert_cache(domain: &str, ip: &str, ttl_secs: u32) -> Result<(), String> {
        if ip.parse::<std::net::Ipv4Addr>().is_err() {
            return Err(format!("invalid IPv4 address: {ip}"));
        }
        #[cfg(unix)]
        {
            let req = nilprotocol::DnsInsertRequest {
                domain: domain.to_string(),
                ip: ip.to_string(),
                ttl_secs,
            };
            let resp: serde_json::Value = Self::request_json(
                nilprotocol::MessageType::DnsInsertCache,
                nilprotocol::MessageType::DnsInsertResult,
                &req,
            )?;
            return match resp.get("inserted").and_then(|v| v.as_bool()) {
                Some(true) => Ok(()),
                _ => Err("dnsd did not confirm the cache insert".to_string()),
            };
        }
        #[cfg(not(unix))]
        {
            let _ = (domain, ip, ttl_secs);
            Err("dnsd socket is unavailable on this platform".into())
        }
    }

    /// Fire-and-forget `try_insert_cache`.
    pub fn insert_cache(domain: &str, ip: &str, ttl_secs: u32) -> bool {
        Self::try_insert_cache(domain, ip, ttl_secs).is_ok()
    }

    #[cfg(unix)]
    fn request_json<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        request: nilprotocol::MessageType,
        expected: nilprotocol::MessageType,
        payload: &T,
    ) -> Result<R, String> {
        let req = nilprotocol::Frame::with_json(request, 1, payload)
            .map_err(|e| format!("could not serialise dns request: {e}"))?;
        Self::request_with_frame(req, expected)
    }

    #[cfg(unix)]
    fn request_with_frame<R: serde::de::DeserializeOwned>(
        req: nilprotocol::Frame,
        expected: nilprotocol::MessageType,
    ) -> Result<R, String> {
        use std::os::unix::net::UnixStream;

        let mut last_err = String::from("dnsd is not reachable on any known socket");
        for sock in socket_candidates() {
            let mut stream = match UnixStream::connect(&sock) {
                Ok(s) => s,
                Err(e) => {
                    last_err = format!("dnsd is not reachable on {sock}: {e}");
                    continue;
                }
            };
            if let Err(e) = nilprotocol::write_frame(&mut stream, &req) {
                last_err = format!("dnsd write on {sock} failed: {e}");
                continue;
            }
            let resp = nilprotocol::read_frame(&mut stream)
                .map_err(|e| format!("dnsd reply read failed: {e}"))?;
            if resp.message_type == u16::from(nilprotocol::MessageType::ErrorResponse) {
                return Err(format!(
                    "dnsd refused the request: {}",
                    String::from_utf8_lossy(&resp.payload)
                ));
            }
            if resp.message_type != u16::from(expected) {
                return Err(format!(
                    "dnsd replied with unexpected message type {:#06x}",
                    resp.message_type
                ));
            }
            return resp
                .parse_json::<R>()
                .map_err(|e| format!("could not parse dnsd reply: {e}"));
        }
        Err(last_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallbacks_are_honest() {
        let resolved = DnsClient::resolve("nonexistent.invalid").unwrap();
        // Either a real answer (daemon running) or the not-found fallback.
        if !resolved.found {
            assert!(resolved.ip.is_none());
        }
        let stats = DnsClient::stats().unwrap();
        if stats.is_simulated {
            assert_eq!(stats.cached_entries, 0);
            assert_eq!(stats.cache_hits, 0);
        }
    }

    #[test]
    fn invalid_insert_ip_is_refused_locally() {
        assert!(DnsClient::try_insert_cache("x.test", "not-an-ip", 60).is_err());
        assert!(!DnsClient::insert_cache("x.test", "999.0.0.1", 60));
    }

    #[test]
    fn socket_candidates_is_never_empty() {
        assert!(!socket_candidates().is_empty());
    }
}
