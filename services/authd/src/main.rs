// services/authd/src/main.rs — Fingerprint Biometric Authentication Daemon (authd)
// Manages biometric fingerprint template enrollment, matching, hardware devfs interfacing,
// and security lockout policies for OnuronOS lockscreen and authentication prompts.

use getrandom::getrandom;
use nilprotocol::{
    AuthPasskeyAssertionPayload, AuthPasskeyRegisterPayload, AuthPasskeyResultPayload,
    AuthPasskeySignPayload, AuthPasskeySummaryPayload, AuthStatusPayload, Frame, MessageType,
    ServiceStatusPayload,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod passkey;
use passkey::{PasskeyAssertion, PasskeyStore, PasskeySummary};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const AUTH_SOCK_PATH: &str = "/run/nilos/auth.sock";
pub const FP_DEV_PATH_FPC: &str = "/dev/fpc1020";
pub const FP_DEV_PATH_GOODIX: &str = "/dev/goodix_fp";
pub const MATCH_THRESHOLD: f32 = 0.85; // 85% feature similarity required
pub const MAX_FAILED_ATTEMPTS: u32 = 5;
pub const LOCKOUT_DURATION_SECS: u64 = 30;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FingerprintTemplate {
    pub id: u32,
    pub name: String,
    pub user_id: u32,
    pub enrolled_at: u64,
    // Kept in memory only (`#[serde(skip)]`): raw biometric material is never
    // persisted to disk — only the salted SHA-256 hash (salt + feature_hash)
    // is stored so a stolen database reveals no usable fingerprints.
    #[serde(skip)]
    pub feature_vector: Vec<u8>,
    pub salt: [u8; 16],
    pub feature_hash: [u8; 32],
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AuthResponse {
    pub success: bool,
    pub matched_id: Option<u32>,
    pub score: f32,
    pub locked_out: bool,
    pub error: Option<String>,
}

/// Computes feature similarity score between enrolled template and probe vector (0.0 to 1.0)
pub fn compute_similarity_score(template: &[u8], probe: &[u8]) -> f32 {
    if template.is_empty() || probe.is_empty() {
        return 0.0;
    }

    let min_len = template.len().min(probe.len());
    let max_len = template.len().max(probe.len());

    let mut total_bit_diff = 0u32;
    for i in 0..min_len {
        total_bit_diff += (template[i] ^ probe[i]).count_ones();
    }
    // Add penalty for length difference
    total_bit_diff += ((max_len - min_len) * 8) as u32;

    let total_bits = (max_len * 8) as f32;
    let matching_bits = total_bits - (total_bit_diff as f32);
    (matching_bits / total_bits).max(0.0)
}

pub struct AuthdState {
    pub templates: Vec<FingerprintTemplate>,
    pub failed_attempts: u32,
    pub locked_until_ts: u64,
    pub next_template_id: u32,
}

pub struct AuthdService {
    pub state: Arc<Mutex<AuthdState>>,
    pub passkeys: Mutex<PasskeyStore>,
    pub storage_dir: PathBuf,
    started_at: Instant,
    request_count: AtomicU64,
}

impl AuthdService {
    pub fn new(storage_dir: PathBuf) -> Self {
        let passkeys = PasskeyStore::load(storage_dir.clone());
        let mut svc = Self {
            state: Arc::new(Mutex::new(AuthdState {
                templates: Vec::new(),
                failed_attempts: 0,
                locked_until_ts: 0,
                next_template_id: 1,
            })),
            passkeys: Mutex::new(passkeys),
            storage_dir,
            started_at: Instant::now(),
            request_count: AtomicU64::new(0),
        };
        svc.load_templates();
        svc
    }

    fn load_templates(&mut self) {
        let file_path = self.storage_dir.join("fingerprints.json");
        if let Ok(content) = fs::read_to_string(file_path) {
            if let Ok(templates) = serde_json::from_str::<Vec<FingerprintTemplate>>(&content) {
                let mut st = self.state.lock().unwrap();
                let max_id = templates.iter().map(|t| t.id).max().unwrap_or(0);
                st.next_template_id = max_id + 1;
                st.templates = templates;
            }
        }
    }

    pub fn save_templates(&self) -> std::io::Result<()> {
        let _ = fs::create_dir_all(&self.storage_dir);
        let file_path = self.storage_dir.join("fingerprints.json");
        let st = self.state.lock().unwrap();
        let json = serde_json::to_string_pretty(&st.templates)?;
        fs::write(file_path, json)
    }

    pub fn enroll_fingerprint(
        &self,
        user_id: u32,
        name: &str,
        feature_vector: Vec<u8>,
    ) -> Result<FingerprintTemplate, String> {
        if feature_vector.is_empty() {
            return Err("Empty feature vector cannot be enrolled".to_string());
        }

        let mut st = self.state.lock().unwrap();
        let id = st.next_template_id;
        st.next_template_id += 1;

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        // Per-template random salt; raw vector is never persisted.
        let mut salt = [0u8; 16];
        if getrandom(&mut salt).is_err() {
            return Err("CSPRNG unavailable".to_string());
        }
        let mut input = Vec::with_capacity(feature_vector.len() + salt.len());
        input.extend(&feature_vector);
        input.extend(&salt);
        let mut hasher = Sha256::new();
        hasher.update(&input);
        let feature_hash = hasher.finalize().into();

        let tmpl = FingerprintTemplate {
            id,
            name: name.to_string(),
            user_id,
            enrolled_at: timestamp,
            feature_vector,
            salt,
            feature_hash,
        };

        st.templates.push(tmpl.clone());
        drop(st);
        let _ = self.save_templates();

        println!(
            "[authd] Enrolled fingerprint '{}' (ID {}) for user {}",
            name, id, user_id
        );
        Ok(tmpl)
    }

    pub fn authenticate(&self, user_id: u32, probe_vector: &[u8], current_ts: u64) -> AuthResponse {
        let mut st = self.state.lock().unwrap();

        // Check if currently locked out
        if current_ts < st.locked_until_ts {
            let remaining = st.locked_until_ts - current_ts;
            return AuthResponse {
                success: false,
                matched_id: None,
                score: 0.0,
                locked_out: true,
                error: Some(format!(
                    "Biometric authentication locked out. Retry in {} seconds.",
                    remaining
                )),
            };
        } else if st.locked_until_ts > 0 {
            st.locked_until_ts = 0;
            st.failed_attempts = 0;
        }

        // Find best match among templates for this user
        let mut best_score = 0.0f32;
        let mut matched_id = None;

        for tmpl in st.templates.iter().filter(|t| t.user_id == user_id) {
            // Compare a salted-hash of the probe against the stored hash.
            let mut probe_input = Vec::with_capacity(probe_vector.len() + 16);
            probe_input.extend(probe_vector);
            probe_input.extend(&tmpl.salt);
            let mut probe_hasher = Sha256::new();
            probe_hasher.update(&probe_input);
            let probe_hash = probe_hasher.finalize();

            if probe_hash[..] == tmpl.feature_hash[..] {
                // Hash matched: score against the (in-memory) enrolled vector.
                let score = compute_similarity_score(&tmpl.feature_vector, probe_vector);
                if score > best_score {
                    best_score = score;
                    if score >= MATCH_THRESHOLD {
                        matched_id = Some(tmpl.id);
                    }
                }
            }
        }

        if let Some(id) = matched_id {
            // Authentication successful! Reset lockout counter
            st.failed_attempts = 0;
            st.locked_until_ts = 0;
            println!(
                "[authd] Biometric auth SUCCESS for user {}: matched template ID {}, score {:.3}",
                user_id, id, best_score
            );
            AuthResponse {
                success: true,
                matched_id: Some(id),
                score: best_score,
                locked_out: false,
                error: None,
            }
        } else {
            // Failure: increment failed attempts
            st.failed_attempts += 1;
            println!(
                "[authd] Biometric auth FAILURE for user {}: score {:.3} (attempt {}/{})",
                user_id, best_score, st.failed_attempts, MAX_FAILED_ATTEMPTS
            );

            let locked = if st.failed_attempts >= MAX_FAILED_ATTEMPTS {
                st.locked_until_ts = current_ts + LOCKOUT_DURATION_SECS;
                println!(
                    "[authd] User {} locked out for {} seconds due to consecutive failures.",
                    user_id, LOCKOUT_DURATION_SECS
                );
                true
            } else {
                false
            };

            AuthResponse {
                success: false,
                matched_id: None,
                score: best_score,
                locked_out: locked,
                error: Some(if locked {
                    "Too many failed attempts. Locked out for 30 seconds.".to_string()
                } else {
                    "Fingerprint not recognized. Try again.".to_string()
                }),
            }
        }
    }

    pub fn handle_frame(&self, frame: &Frame) -> Frame {
        let req_count = self.request_count.fetch_add(1, Ordering::Relaxed) + 1;
        match MessageType::from(frame.message_type) {
            MessageType::Ping => Frame::new(MessageType::Pong, frame.request_id, b"pong".to_vec()),
            MessageType::ServiceStatusRequest => {
                let hw = detect_fingerprint_hardware();
                let payload = ServiceStatusPayload {
                    service_name: "authd".to_string(),
                    is_ready: true,
                    is_simulated: hw.is_none(),
                    backend_name: hw.unwrap_or("simulated").to_string(),
                    uptime_secs: self.started_at.elapsed().as_secs(),
                    request_count: req_count,
                    last_error: None,
                };
                encode_json_frame(
                    MessageType::ServiceStatusResponse,
                    frame.request_id,
                    &payload,
                )
            }
            MessageType::AuthGetStatus => {
                let hw_detected = detect_fingerprint_hardware().is_some();
                let now_ts = current_unix_secs();
                let (enrolled_fingerprints, locked_out) = {
                    let st = self.state.lock().unwrap();
                    (st.templates.len() as u32, now_ts < st.locked_until_ts)
                };
                let enrolled_passkeys = self.passkeys.lock().unwrap().list_summaries().len() as u32;
                let payload = AuthStatusPayload {
                    hardware_detected: hw_detected,
                    enrolled_fingerprints,
                    enrolled_passkeys,
                    locked_out,
                    is_simulated: !hw_detected,
                };
                encode_json_frame(MessageType::AuthStatusInfo, frame.request_id, &payload)
            }
            MessageType::AuthPasskeyRegister => {
                let req: AuthPasskeyRegisterPayload = match frame.parse_json() {
                    Ok(v) => v,
                    Err(e) => {
                        return error_frame(
                            frame.request_id,
                            format!("invalid register payload: {e}"),
                        );
                    }
                };
                let res = self
                    .passkeys
                    .lock()
                    .unwrap()
                    .register(&req.rp_id, &req.user_handle);
                match res {
                    Ok(summary) => {
                        let payload = AuthPasskeyResultPayload {
                            ok: true,
                            summary: Some(summary_to_wire(summary)),
                            summaries: Vec::new(),
                            assertion: None,
                            verified: None,
                            error: None,
                        };
                        encode_json_frame(
                            MessageType::AuthPasskeyResult,
                            frame.request_id,
                            &payload,
                        )
                    }
                    Err(err) => error_frame(frame.request_id, err),
                }
            }
            MessageType::AuthPasskeyList => {
                let summaries = self
                    .passkeys
                    .lock()
                    .unwrap()
                    .list_summaries()
                    .into_iter()
                    .map(summary_to_wire)
                    .collect();
                let payload = AuthPasskeyResultPayload {
                    ok: true,
                    summary: None,
                    summaries,
                    assertion: None,
                    verified: None,
                    error: None,
                };
                encode_json_frame(MessageType::AuthPasskeyResult, frame.request_id, &payload)
            }
            MessageType::AuthPasskeySign => {
                let req: AuthPasskeySignPayload = match frame.parse_json() {
                    Ok(v) => v,
                    Err(e) => {
                        return error_frame(frame.request_id, format!("invalid sign payload: {e}"));
                    }
                };
                let res = self
                    .passkeys
                    .lock()
                    .unwrap()
                    .sign_assertion(&req.rp_id, &req.challenge);
                match res {
                    Ok(assertion) => {
                        let payload = AuthPasskeyResultPayload {
                            ok: true,
                            summary: None,
                            summaries: Vec::new(),
                            assertion: Some(assertion_to_wire(assertion)),
                            verified: None,
                            error: None,
                        };
                        encode_json_frame(
                            MessageType::AuthPasskeyResult,
                            frame.request_id,
                            &payload,
                        )
                    }
                    Err(err) => error_frame(frame.request_id, err),
                }
            }
            MessageType::AuthPasskeyVerify => {
                let req: AuthPasskeyAssertionPayload = match frame.parse_json() {
                    Ok(v) => v,
                    Err(e) => {
                        return error_frame(
                            frame.request_id,
                            format!("invalid verify payload: {e}"),
                        );
                    }
                };
                let assertion = assertion_from_wire(req);
                let res = self.passkeys.lock().unwrap().verify_assertion(&assertion);
                match res {
                    Ok(valid) => {
                        let payload = AuthPasskeyResultPayload {
                            ok: valid,
                            summary: None,
                            summaries: Vec::new(),
                            assertion: None,
                            verified: Some(valid),
                            error: if valid {
                                None
                            } else {
                                Some("signature verification failed".to_string())
                            },
                        };
                        encode_json_frame(
                            MessageType::AuthPasskeyResult,
                            frame.request_id,
                            &payload,
                        )
                    }
                    Err(err) => error_frame(frame.request_id, err),
                }
            }
            _ => Frame::new(
                MessageType::ErrorResponse,
                frame.request_id,
                b"unsupported message type".to_vec(),
            ),
        }
    }
}

fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn encode_json_frame<T: Serialize>(msg_type: MessageType, request_id: u64, value: &T) -> Frame {
    Frame::with_json(msg_type, request_id, value).unwrap_or_else(|e| {
        Frame::new(
            MessageType::ErrorResponse,
            request_id,
            format!("encode error: {e}").into_bytes(),
        )
    })
}

fn error_frame(request_id: u64, msg: String) -> Frame {
    Frame::new(MessageType::ErrorResponse, request_id, msg.into_bytes())
}

fn summary_to_wire(s: PasskeySummary) -> AuthPasskeySummaryPayload {
    AuthPasskeySummaryPayload {
        credential_id: s.credential_id,
        rp_id: s.rp_id,
        user_handle: s.user_handle,
        public_key_hex: s.public_key_hex,
        sign_count: s.sign_count,
    }
}

fn assertion_to_wire(a: PasskeyAssertion) -> AuthPasskeyAssertionPayload {
    AuthPasskeyAssertionPayload {
        credential_id: a.credential_id,
        rp_id: a.rp_id,
        authenticator_data: a.authenticator_data,
        client_data_hash: a.client_data_hash,
        signature_hex: a.signature_hex,
        sign_count: a.sign_count,
    }
}

fn assertion_from_wire(a: AuthPasskeyAssertionPayload) -> PasskeyAssertion {
    PasskeyAssertion {
        credential_id: a.credential_id,
        rp_id: a.rp_id,
        authenticator_data: a.authenticator_data,
        client_data_hash: a.client_data_hash,
        signature_hex: a.signature_hex,
        sign_count: a.sign_count,
    }
}

#[cfg(unix)]
fn ipc_socket_path() -> String {
    std::env::var("ONURON_AUTH_SOCKET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| AUTH_SOCK_PATH.to_string())
}

/// Checks if hardware fingerprint device exists in devfs
pub fn detect_fingerprint_hardware() -> Option<&'static str> {
    if Path::new(FP_DEV_PATH_FPC).exists() {
        Some(FP_DEV_PATH_FPC)
    } else if Path::new(FP_DEV_PATH_GOODIX).exists() {
        Some(FP_DEV_PATH_GOODIX)
    } else {
        None
    }
}

fn main() {
    println!("[authd] Fingerprint Biometric & Passkey Authentication Daemon starting...");
    let hw = detect_fingerprint_hardware().unwrap_or("simulated / mock");
    println!("[authd] Hardware driver interface: {}", hw);

    let storage_dir = PathBuf::from("/data/system/auth");
    let service = Arc::new(AuthdService::new(storage_dir));

    let count = service.state.lock().unwrap().templates.len();
    let pk_count = service.passkeys.lock().unwrap().list_summaries().len();
    println!(
        "[authd] Loaded {} enrolled fingerprint templates and {} passkeys.",
        count, pk_count
    );

    #[cfg(unix)]
    {
        let sock_path = ipc_socket_path();
        let ipc_bound = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let svc_ipc = Arc::clone(&service);
        let bound = Arc::clone(&ipc_bound);
        let bind_path = sock_path.clone();

        std::thread::spawn(move || {
            let listener = match nilsd::first_listener_or_bind(&bind_path) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!(
                        "[authd] [ FAIL ] Could not bind IPC socket {}: {}",
                        bind_path, e
                    );
                    return;
                }
            };
            bound.store(true, Ordering::SeqCst);
            println!("[authd] [  OK  ] IPC Server listening on {}", bind_path);

            let policy = nilsd::auth::load_default_policy();
            for mut sock in listener.incoming().flatten() {
                // Biometric/passkey requests are privileged: deny peers that the
                // IPC policy does not list for authd (C1 deny-by-default).
                if !nilsd::auth::authorize_stream(&policy, "authd", &sock) {
                    continue;
                }
                let svc = Arc::clone(&svc_ipc);
                std::thread::spawn(move || {
                    while let Ok(frame) = Frame::read_from(&mut sock) {
                        let resp = svc.handle_frame(&frame);
                        if let Err(e) = resp.write_to(&mut sock) {
                            eprintln!("[authd] IPC send error: {}", e);
                            break;
                        }
                    }
                });
            }
        });

        for _ in 0..100 {
            if ipc_bound.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        if ipc_bound.load(Ordering::SeqCst) {
            let _ = nilsd::notify_ready("authd", Some(&sock_path));
            println!("[authd] [  OK  ] Auth daemon active ({})", sock_path);
        } else {
            eprintln!(
                "[authd] [ FAIL ] IPC unavailable on {}; auth service cannot be queried",
                sock_path
            );
        }
    }

    #[cfg(not(unix))]
    {
        println!("[authd] Unix IPC listener inactive on non-Unix host; running wait loop.");
    }

    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_similarity_score_exact_match() {
        let v1 = vec![0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc];
        let v2 = vec![0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc];
        let score = compute_similarity_score(&v1, &v2);
        assert!((score - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_similarity_score_slight_variation() {
        let v1 = vec![0x00; 32];
        let mut v2 = vec![0x00; 32];
        // Flip 2 bits out of 256 bits (similarity should be 254 / 256 = 0.992)
        v2[0] = 0x03;
        let score = compute_similarity_score(&v1, &v2);
        assert!(score > 0.99);
    }

    #[test]
    fn test_enrollment_and_authentication_flow() {
        let tmp = std::env::temp_dir().join(format!("test_authd_{}", std::process::id()));
        let svc = AuthdService::new(tmp.clone());

        let tmpl_data = vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x11, 0x22];
        let enrolled = svc
            .enroll_fingerprint(1000, "Right Thumb", tmpl_data.clone())
            .expect("Enroll");
        assert_eq!(enrolled.name, "Right Thumb");

        // Auth with identical probe
        let resp_ok = svc.authenticate(1000, &tmpl_data, 1000);
        assert!(resp_ok.success);
        assert_eq!(resp_ok.matched_id, Some(enrolled.id));
        assert!(resp_ok.score > 0.99);

        // Auth with wrong user
        let resp_wrong_user = svc.authenticate(1001, &tmpl_data, 1000);
        assert!(!resp_wrong_user.success);

        // Auth with completely different probe
        let wrong_probe = vec![0x55; 8];
        let resp_fail = svc.authenticate(1000, &wrong_probe, 1000);
        assert!(!resp_fail.success);

        let _ = fs::remove_dir_all(tmp);
    }

    #[test]
    fn test_lockout_after_max_failed_attempts() {
        let tmp = std::env::temp_dir().join(format!("test_authd_lockout_{}", std::process::id()));
        let svc = AuthdService::new(tmp.clone());

        let tmpl_data = vec![0x01, 0x02, 0x03, 0x04];
        svc.enroll_fingerprint(1000, "Index", tmpl_data)
            .expect("Enroll");

        let bad_probe = vec![0xfe, 0xfd, 0xfc, 0xfb];

        // Fail 4 times
        for i in 1..=4 {
            let r = svc.authenticate(1000, &bad_probe, 1000 + i);
            assert!(!r.success);
            assert!(!r.locked_out);
        }

        // 5th failure triggers lockout
        let r5 = svc.authenticate(1000, &bad_probe, 1005);
        assert!(!r5.success);
        assert!(r5.locked_out);

        // Immediate retry is blocked
        let r_blocked = svc.authenticate(1000, &bad_probe, 1010);
        assert!(r_blocked.locked_out);
        assert!(r_blocked.error.unwrap().contains("locked out"));

        // After 30 seconds lockout expires
        let r_recovered = svc.authenticate(1000, &bad_probe, 1005 + 31);
        assert!(!r_recovered.locked_out); // lockout ended

        let _ = fs::remove_dir_all(tmp);
    }

    #[test]
    fn test_handle_frame_ping_and_status() {
        let tmp = std::env::temp_dir().join(format!("test_authd_status_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let svc = AuthdService::new(tmp.clone());

        let pong = svc.handle_frame(&Frame::new(MessageType::Ping, 1, Vec::new()));
        assert_eq!(MessageType::from(pong.message_type), MessageType::Pong);
        assert_eq!(pong.request_id, 1);
        assert_eq!(pong.payload, b"pong");

        let svc_status = svc.handle_frame(&Frame::new(
            MessageType::ServiceStatusRequest,
            2,
            Vec::new(),
        ));
        assert_eq!(
            MessageType::from(svc_status.message_type),
            MessageType::ServiceStatusResponse
        );
        let status_payload: ServiceStatusPayload = svc_status.parse_json().unwrap();
        assert_eq!(status_payload.service_name, "authd");
        assert!(status_payload.is_ready);
        assert!(status_payload.request_count >= 2);

        let auth_status = svc.handle_frame(&Frame::new(MessageType::AuthGetStatus, 3, Vec::new()));
        assert_eq!(
            MessageType::from(auth_status.message_type),
            MessageType::AuthStatusInfo
        );
        let auth_payload: AuthStatusPayload = auth_status.parse_json().unwrap();
        assert_eq!(auth_payload.enrolled_fingerprints, 0);
        assert_eq!(auth_payload.enrolled_passkeys, 0);
        assert!(!auth_payload.locked_out);

        let unknown = svc.handle_frame(&Frame::new(MessageType::Custom(0x7777), 4, Vec::new()));
        assert_eq!(
            MessageType::from(unknown.message_type),
            MessageType::ErrorResponse
        );

        let _ = fs::remove_dir_all(tmp);
    }

    #[test]
    fn test_handle_frame_passkey_lifecycle_and_tamper_rejection() {
        let tmp = std::env::temp_dir().join(format!("test_authd_passkey_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let svc = AuthdService::new(tmp.clone());

        // 1. Register passkey
        let reg_req = Frame::with_json(
            MessageType::AuthPasskeyRegister,
            10,
            &AuthPasskeyRegisterPayload {
                rp_id: "upi.npci.org.in".into(),
                user_handle: "joy@onuron".into(),
            },
        )
        .unwrap();
        let reg_resp = svc.handle_frame(&reg_req);
        assert_eq!(
            MessageType::from(reg_resp.message_type),
            MessageType::AuthPasskeyResult
        );
        let reg_res: AuthPasskeyResultPayload = reg_resp.parse_json().unwrap();
        assert!(reg_res.ok);
        let summary = reg_res.summary.expect("summary returned");
        assert_eq!(summary.rp_id, "upi.npci.org.in");
        assert_eq!(summary.sign_count, 0);

        // 2. List passkeys
        let list_resp = svc.handle_frame(&Frame::new(MessageType::AuthPasskeyList, 11, Vec::new()));
        assert_eq!(
            MessageType::from(list_resp.message_type),
            MessageType::AuthPasskeyResult
        );
        let list_res: AuthPasskeyResultPayload = list_resp.parse_json().unwrap();
        assert!(list_res.ok);
        assert_eq!(list_res.summaries.len(), 1);
        assert_eq!(list_res.summaries[0].credential_id, summary.credential_id);

        // 3. AuthGetStatus reflects enrolled passkey count
        let status_resp = svc.handle_frame(&Frame::new(MessageType::AuthGetStatus, 12, Vec::new()));
        let status: AuthStatusPayload = status_resp.parse_json().unwrap();
        assert_eq!(status.enrolled_passkeys, 1);

        // 4. Sign assertion
        let sign_req = Frame::with_json(
            MessageType::AuthPasskeySign,
            13,
            &AuthPasskeySignPayload {
                rp_id: "upi.npci.org.in".into(),
                challenge: b"challenge-nonce-99".to_vec(),
            },
        )
        .unwrap();
        let sign_resp = svc.handle_frame(&sign_req);
        assert_eq!(
            MessageType::from(sign_resp.message_type),
            MessageType::AuthPasskeyResult
        );
        let sign_res: AuthPasskeyResultPayload = sign_resp.parse_json().unwrap();
        assert!(sign_res.ok);
        let mut assertion = sign_res.assertion.expect("assertion returned");
        assert_eq!(assertion.sign_count, 1);

        // 5. Verify valid assertion
        let verify_req = Frame::with_json(MessageType::AuthPasskeyVerify, 14, &assertion).unwrap();
        let verify_resp = svc.handle_frame(&verify_req);
        let verify_res: AuthPasskeyResultPayload = verify_resp.parse_json().unwrap();
        assert!(verify_res.ok);
        assert_eq!(verify_res.verified, Some(true));

        // 6. Tamper rejection
        assertion.client_data_hash[0] ^= 0xff;
        let tamper_req = Frame::with_json(MessageType::AuthPasskeyVerify, 15, &assertion).unwrap();
        let tamper_resp = svc.handle_frame(&tamper_req);
        assert_eq!(
            MessageType::from(tamper_resp.message_type),
            MessageType::AuthPasskeyResult
        );
        let tamper_res: AuthPasskeyResultPayload = tamper_resp.parse_json().unwrap();
        assert!(!tamper_res.ok);
        assert_eq!(tamper_res.verified, Some(false));

        // 7. Unknown RP returns ErrorResponse
        let bad_sign = Frame::with_json(
            MessageType::AuthPasskeySign,
            16,
            &AuthPasskeySignPayload {
                rp_id: "unknown.example".into(),
                challenge: b"123".to_vec(),
            },
        )
        .unwrap();
        let bad_resp = svc.handle_frame(&bad_sign);
        assert_eq!(
            MessageType::from(bad_resp.message_type),
            MessageType::ErrorResponse
        );

        // 8. Reload from disk preserves passkeys.json
        let reloaded = AuthdService::new(tmp.clone());
        let reload_list =
            reloaded.handle_frame(&Frame::new(MessageType::AuthPasskeyList, 17, Vec::new()));
        let reload_res: AuthPasskeyResultPayload = reload_list.parse_json().unwrap();
        assert_eq!(reload_res.summaries.len(), 1);
        assert_eq!(reload_res.summaries[0].sign_count, 1);

        let _ = fs::remove_dir_all(tmp);
    }

    #[cfg(unix)]
    #[test]
    fn test_unix_socket_ipc_roundtrip() {
        use std::os::unix::net::{UnixListener, UnixStream};

        let tmp = std::env::temp_dir().join(format!("test_authd_sock_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let sock_path = tmp.join("auth.sock");

        let svc = Arc::new(AuthdService::new(tmp.clone()));
        let listener = UnixListener::bind(&sock_path).unwrap();
        let svc_srv = Arc::clone(&svc);
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                while let Ok(frame) = Frame::read_from(&mut stream) {
                    let resp = svc_srv.handle_frame(&frame);
                    if resp.write_to(&mut stream).is_err() {
                        break;
                    }
                }
            }
        });

        let mut client = UnixStream::connect(&sock_path).unwrap();
        Frame::new(MessageType::AuthGetStatus, 1, Vec::new())
            .write_to(&mut client)
            .unwrap();
        let resp = Frame::read_from(&mut client).unwrap();
        assert_eq!(
            MessageType::from(resp.message_type),
            MessageType::AuthStatusInfo
        );
        let status: AuthStatusPayload = resp.parse_json().unwrap();
        assert_eq!(status.enrolled_passkeys, 0);
        drop(client);
        let _ = handle.join();
        let _ = fs::remove_dir_all(tmp);
    }
}
