// softbus/src/quic.rs — Real QUIC/TLS 1.3 transport (Linux/Unix only)
// On Windows dev-hosts this module is excluded from compilation since
// quinn/rustls/ring require gcc/MinGW to build their C extensions.
#![cfg(unix)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use quinn::{ClientConfig, Connection, Endpoint, ServerConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

// ── Certificate generation ────────────────────────────────────────────────────

pub fn generate_self_signed_cert(
    device_id: &str,
) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>), String> {
    let subject_alt_names = vec![format!("{device_id}.nilbus.local"), device_id.to_string()];
    let cert =
        rcgen::generate_simple_self_signed(subject_alt_names).map_err(|e| format!("rcgen: {e}"))?;

    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der())
        .map_err(|e| format!("key_der: {e}"))?;

    Ok((cert_der, key_der))
}

// ── Server endpoint ───────────────────────────────────────────────────────────

pub fn make_server_endpoint(
    bind_addr: SocketAddr,
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
) -> Result<Endpoint, String> {
    let server_crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|e| format!("rustls ServerConfig: {e}"))?;

    let quic_server_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(server_crypto)
        .map_err(|e| format!("quinn QuicServerConfig: {e}"))?;
    let server_config = ServerConfig::with_crypto(Arc::new(quic_server_crypto));

    let endpoint = Endpoint::server(server_config, bind_addr)
        .map_err(|e| format!("QUIC server bind {bind_addr}: {e}"))?;

    println!("[nilbus:quic] QUIC/TLS 1.3 server listening on {bind_addr}");
    Ok(endpoint)
}

// ── TOFU certificate verifier ─────────────────────────────────────────────────

/// Where the first-seen certificate fingerprint of each peer is remembered.
/// Override with NILBUS_KNOWN_PEERS (used by tests).
fn known_peers_path() -> PathBuf {
    if let Ok(path) = std::env::var("NILBUS_KNOWN_PEERS") {
        return PathBuf::from(path);
    }
    let base = match std::env::var("XDG_STATE_HOME") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/var/lib".to_string());
            PathBuf::from(home).join(".local/state")
        }
    };
    base.join("nilbus").join("known_peers.json")
}

fn load_pins() -> HashMap<String, String> {
    std::fs::read(known_peers_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn persist_pins(pins: &HashMap<String, String>) {
    let path = known_peers_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match serde_json::to_vec_pretty(pins) {
        Ok(bytes) => {
            if let Err(e) = std::fs::write(&path, bytes) {
                eprintln!("[nilbus:quic] could not persist known peers to {}: {e}", path.display());
            }
        }
        Err(e) => eprintln!("[nilbus:quic] could not serialize known peers: {e}"),
    }
}

fn pins() -> &'static Mutex<HashMap<String, String>> {
    static PINS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    PINS.get_or_init(|| Mutex::new(load_pins()))
}

fn cert_fingerprint(der: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(der);
    hex::encode(hasher.finalize())
}

fn supported_algorithms() -> rustls::crypto::WebPkiSupportedAlgorithms {
    rustls::crypto::ring::default_provider().signature_verification_algorithms
}

#[derive(Debug)]
struct ToFUVerifier {
    expected_id: String,
}

impl rustls::client::danger::ServerCertVerifier for ToFUVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let expected_name = format!("{}.nilbus.local", self.expected_id);
        let name_matches = match server_name {
            rustls::pki_types::ServerName::DnsName(name) => {
                let name = name.as_ref();
                name == expected_name || name == self.expected_id
            }
            _ => false,
        };
        if !name_matches {
            return Err(rustls::Error::General(format!(
                "nilbus: certificate presented for {server_name:?}, expected {expected_name}"
            )));
        }

        // Trust on first use: remember the certificate seen for this peer and
        // refuse any other certificate later. Without the pin every peer is
        // trivially impersonatable on the LAN.
        let presented = cert_fingerprint(end_entity.as_ref());
        let mut known = pins().lock().unwrap_or_else(|e| e.into_inner());
        match known.get(&self.expected_id) {
            Some(pinned) if pinned != &presented => Err(rustls::Error::General(format!(
                "nilbus: certificate for {} does not match the pinned certificate",
                self.expected_id
            ))),
            Some(_) => Ok(rustls::client::danger::ServerCertVerified::assertion()),
            None => {
                known.insert(self.expected_id.clone(), presented);
                persist_pins(&known);
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &supported_algorithms())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &supported_algorithms())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        supported_algorithms().supported_schemes()
    }
}

// ── Active QUIC peer session ──────────────────────────────────────────────────

pub struct QuicPeerSession {
    connection: Connection,
}

impl QuicPeerSession {
    pub async fn connect(
        local_endpoint: &Endpoint,
        remote_addr: SocketAddr,
        remote_id: &str,
    ) -> Result<Self, String> {
        let client_crypto = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(ToFUVerifier {
                expected_id: remote_id.to_string(),
            }))
            .with_no_client_auth();

        let quic_client_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(client_crypto)
            .map_err(|e| format!("quinn QuicClientConfig: {e}"))?;
        let client_config = ClientConfig::new(Arc::new(quic_client_crypto));

        let server_name = format!("{remote_id}.nilbus.local");
        let connecting = local_endpoint
            .connect_with(client_config, remote_addr, &server_name)
            .map_err(|e| format!("connect({remote_addr}): {e}"))?;

        let connection = tokio::time::timeout(Duration::from_secs(5), connecting)
            .await
            .map_err(|_| format!("connect timeout to {remote_addr}"))?
            .map_err(|e| format!("QUIC handshake: {e}"))?;

        println!("[nilbus:quic] TLS 1.3 QUIC stream established → {remote_id} @ {remote_addr}");

        Ok(Self { connection })
    }

    pub async fn send_packet(&self, data: &[u8]) -> Result<(), String> {
        let mut send = self
            .connection
            .open_uni()
            .await
            .map_err(|e| format!("open_uni: {e}"))?;

        let len = (data.len() as u32).to_le_bytes();
        send.write_all(&len)
            .await
            .map_err(|e| format!("write len: {e}"))?;
        send.write_all(data)
            .await
            .map_err(|e| format!("write data: {e}"))?;
        send.finish().map_err(|e| format!("finish: {e}"))?;
        Ok(())
    }
}
