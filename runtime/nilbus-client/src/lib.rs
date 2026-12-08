// runtime/nilbus-client/src/lib.rs — Client library for Onuron OS SoftBus (Super Device)
//
// Communicates with the nilbus daemon via /run/nilos/bus.sock (using both
// nilprotocol framed IPC and plain-text fallback) and maintains the local
// paired-peer registry at /data/nilos/softbus_peers.json.

use std::fs::{self, File};
use std::io::Write;
#[cfg(unix)]
use std::io::{BufRead, BufReader};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use nilprotocol::{Frame, MessageType};
pub use nilprotocol::{
    SoftBusCapability, SoftBusDeviceKind, SoftBusHandoffAck, SoftBusHandoffEnvelope,
    SoftBusPeerProfile, SoftBusPeersPayload,
};
use serde::{Deserialize, Serialize};

pub const BUS_SOCK: &str = "/run/nilos/bus.sock";
pub const PEERS_FILE: &str = "/data/nilos/softbus_peers.json";

fn default_device_kind() -> SoftBusDeviceKind {
    SoftBusDeviceKind::Tablet
}

fn default_capabilities() -> Vec<SoftBusCapability> {
    vec![
        SoftBusCapability::ClipboardSync,
        SoftBusCapability::TaskHandoff,
        SoftBusCapability::FileDrop,
    ]
}

/// A discovered or paired peer returned by `get_nearby_peers()`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Peer {
    pub device_id: String,
    pub addr: String,
    pub quic_port: u16,
    #[serde(default)]
    pub display_name: String,
    #[serde(default = "default_device_kind")]
    pub kind: SoftBusDeviceKind,
    #[serde(default)]
    pub trusted: bool,
    #[serde(default = "default_capabilities")]
    pub capabilities: Vec<SoftBusCapability>,
}

impl Peer {
    pub fn into_profile(self) -> SoftBusPeerProfile {
        let display_name = if self.display_name.is_empty() {
            self.device_id.clone()
        } else {
            self.display_name
        };
        SoftBusPeerProfile {
            device_id: self.device_id,
            display_name,
            kind: self.kind,
            addr: self.addr,
            quic_port: self.quic_port,
            trusted: self.trusted,
            capabilities: self.capabilities,
        }
    }
}

pub struct SoftBusClient;

impl SoftBusClient {
    pub fn is_daemon_active() -> bool {
        Path::new(BUS_SOCK).exists()
    }

    pub fn default_peers_path() -> PathBuf {
        let p = Path::new(PEERS_FILE);
        if p.parent().map(|d| d.exists()).unwrap_or(false) || Path::new("/data").exists() {
            p.to_path_buf()
        } else {
            std::env::temp_dir().join("onuron_softbus_peers.json")
        }
    }

    pub fn load_paired_peers_from(path: &Path) -> Vec<Peer> {
        if !path.exists() {
            return Vec::new();
        }
        match fs::read_to_string(path) {
            Ok(text) => serde_json::from_str::<Vec<Peer>>(&text).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    pub fn save_paired_peers_to(path: &Path, peers: &[Peer]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("tmp");
        let bytes = serde_json::to_vec_pretty(peers).map_err(|e| e.to_string())?;
        {
            let mut f = File::create(&tmp).map_err(|e| e.to_string())?;
            f.write_all(&bytes).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    pub fn pair_peer_to(
        path: &Path,
        device_id: &str,
        addr: &str,
        quic_port: u16,
    ) -> Result<Peer, String> {
        Self::pair_peer_profile_to(
            path,
            device_id,
            device_id,
            SoftBusDeviceKind::Tablet,
            addr,
            quic_port,
            default_capabilities(),
        )
    }

    pub fn pair_peer_profile_to(
        path: &Path,
        device_id: &str,
        display_name: &str,
        kind: SoftBusDeviceKind,
        addr: &str,
        quic_port: u16,
        capabilities: Vec<SoftBusCapability>,
    ) -> Result<Peer, String> {
        let id = device_id.trim();
        let addr_clean = addr.trim();
        if id.is_empty() || addr_clean.is_empty() {
            return Err("device_id and address cannot be empty".into());
        }
        let mut peers = Self::load_paired_peers_from(path);
        let peer = Peer {
            device_id: id.to_string(),
            addr: addr_clean.to_string(),
            quic_port,
            display_name: display_name.trim().to_string(),
            kind,
            trusted: true,
            capabilities,
        };
        if let Some(existing) = peers.iter_mut().find(|p| p.device_id == id) {
            *existing = peer.clone();
        } else {
            peers.push(peer.clone());
        }
        Self::save_paired_peers_to(path, &peers)?;
        Ok(peer)
    }

    pub fn unpair_peer_from(path: &Path, device_id: &str) -> Result<bool, String> {
        let mut peers = Self::load_paired_peers_from(path);
        let prev = peers.len();
        peers.retain(|p| p.device_id != device_id.trim());
        if peers.len() < prev {
            Self::save_paired_peers_to(path, &peers)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Returns Super Device peer profiles over `nilprotocol` when `nilbus` is active,
    /// or paired-only peers with `is_simulated = true` when the daemon is offline.
    pub fn list_super_device_peers() -> SoftBusPeersPayload {
        #[cfg(unix)]
        if let Ok(mut stream) = UnixStream::connect(BUS_SOCK) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let req = Frame::new(MessageType::SoftBusListPeers, 1, Vec::new());
            if req.write_to(&mut stream).is_ok() {
                if let Ok(resp) = Frame::read_from(&mut stream) {
                    if resp.message_type == u16::from(MessageType::SoftBusPeersInfo) {
                        if let Ok(payload) = resp.parse_json::<SoftBusPeersPayload>() {
                            return payload;
                        }
                    }
                }
            }
        }

        let paired = Self::load_paired_peers_from(&Self::default_peers_path())
            .into_iter()
            .map(Peer::into_profile)
            .collect();
        SoftBusPeersPayload {
            local_device_id: "onuron-local".to_string(),
            peers: paired,
            is_simulated: !Self::is_daemon_active(),
        }
    }

    /// Returns the list of peers currently known to the local nilbus daemon,
    /// merged with locally paired peers on disk.
    pub fn get_nearby_peers() -> Result<Vec<Peer>, String> {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut combined = Self::load_paired_peers_from(&Self::default_peers_path());

        #[cfg(unix)]
        {
            if let Ok(mut stream) = UnixStream::connect(BUS_SOCK) {
                stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                if stream.write_all(b"LIST_PEERS\n").is_ok() {
                    let mut response = String::new();
                    if BufReader::new(&stream).read_line(&mut response).is_ok() {
                        let response = response.trim();
                        if response != "EMPTY" && !response.is_empty() {
                            for entry in response.split(',').filter(|s| !s.is_empty()) {
                                let peer = if let Some((id, addr_port)) = entry.split_once('@') {
                                    let (addr, port) =
                                        addr_port.rsplit_once(':').unwrap_or((addr_port, "7979"));
                                    Peer {
                                        device_id: id.to_string(),
                                        addr: addr.to_string(),
                                        quic_port: port.parse().unwrap_or(7979),
                                        display_name: id.to_string(),
                                        kind: SoftBusDeviceKind::Phone,
                                        trusted: false,
                                        capabilities: default_capabilities(),
                                    }
                                } else {
                                    Peer {
                                        device_id: entry.to_string(),
                                        addr: String::new(),
                                        quic_port: 7979,
                                        display_name: entry.to_string(),
                                        kind: SoftBusDeviceKind::Phone,
                                        trusted: false,
                                        capabilities: default_capabilities(),
                                    }
                                };
                                if !combined.iter().any(|p| p.device_id == peer.device_id) {
                                    combined.push(peer);
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(combined)
    }

    /// Sends a typed Super Device task/continuity handoff envelope over `nilprotocol`.
    pub fn send_handoff_envelope(
        envelope: &SoftBusHandoffEnvelope,
    ) -> Result<SoftBusHandoffAck, String> {
        #[cfg(unix)]
        {
            if let Ok(mut stream) = UnixStream::connect(BUS_SOCK) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let req = Frame::with_json(MessageType::SoftBusHandoffTask, 1, envelope)
                    .map_err(|e| e.to_string())?;
                req.write_to(&mut stream).map_err(|e| e.to_string())?;
                let resp = Frame::read_from(&mut stream).map_err(|e| e.to_string())?;
                if resp.message_type == u16::from(MessageType::SoftBusHandoffResult) {
                    return resp
                        .parse_json::<SoftBusHandoffAck>()
                        .map_err(|e| e.to_string());
                }
                return Err(String::from_utf8_lossy(&resp.payload).to_string());
            }
        }

        Err(format!(
            "SoftBus daemon ({BUS_SOCK}) is offline; cannot handoff {} ({:?}) to {}",
            envelope.app_id, envelope.capability, envelope.target_device_id
        ))
    }

    /// Send a handoff request to a peer.
    /// `payload` is forwarded verbatim via QUIC to `peer_id`.
    /// Returns the daemon's response line.
    pub fn send_handoff(peer_id: &str, app_id: &str, payload: &[u8]) -> Result<String, String> {
        #[cfg(unix)]
        {
            if let Ok(mut stream) = UnixStream::connect(BUS_SOCK) {
                let hex_payload = hex_encode(payload);
                let cmd = format!("HANDOFF {peer_id} {app_id} {hex_payload}\n");
                stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
                stream
                    .write_all(cmd.as_bytes())
                    .map_err(|e| e.to_string())?;

                let mut response = String::new();
                BufReader::new(&stream)
                    .read_line(&mut response)
                    .map_err(|e| e.to_string())?;

                let response = response.trim().to_string();
                if response.starts_with("ERR") {
                    return Err(response);
                } else {
                    return Ok(response);
                }
            }
        }

        Err(format!(
            "SoftBus daemon ({BUS_SOCK}) is offline; cannot handoff to {peer_id}/{app_id} ({} bytes)",
            payload.len()
        ))
    }

    /// Ping a peer to check if it is currently reachable.
    pub fn ping(peer_id: &str) -> bool {
        #[cfg(unix)]
        {
            let cmd = format!("PING {peer_id}\n");
            if let Ok(mut stream) = UnixStream::connect(BUS_SOCK) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                if stream.write_all(cmd.as_bytes()).is_ok() {
                    let mut resp = String::new();
                    let _ = BufReader::new(&stream).read_line(&mut resp);
                    return resp.trim().starts_with("OK");
                }
            }
        }
        let _ = peer_id;
        false
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pair_load_and_unpair_peers() {
        let dir = std::env::temp_dir().join("onuron_softbus_client_test");
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("peers.json");

        assert!(SoftBusClient::load_paired_peers_from(&file).is_empty());

        let p =
            SoftBusClient::pair_peer_to(&file, "onuron-tablet-1", "192.168.1.42", 7979).unwrap();
        assert_eq!(p.device_id, "onuron-tablet-1");
        assert_eq!(p.addr, "192.168.1.42");
        assert!(p.trusted);
        assert!(p.capabilities.contains(&SoftBusCapability::TaskHandoff));

        let list = SoftBusClient::load_paired_peers_from(&file);
        assert_eq!(list.len(), 1);

        assert!(SoftBusClient::unpair_peer_from(&file, "onuron-tablet-1").unwrap());
        assert!(SoftBusClient::load_paired_peers_from(&file).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_handoff_envelope_fails_closed_when_daemon_offline() {
        let env = SoftBusHandoffEnvelope {
            target_device_id: "onuron-tv-1".into(),
            app_id: "music".into(),
            capability: SoftBusCapability::AudioSink,
            state_json: r#"{"track":"rabindra"}"#.into(),
        };
        let res = SoftBusClient::send_handoff_envelope(&env);
        assert!(res.is_err());
    }
}
