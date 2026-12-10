// services/telephonyd/src/main.rs — Onuron OS Cellular Modem & Telephony Daemon (telephonyd)
// Discovers baseband cellular modems (/dev/ttyUSB*, /dev/cdc-wdm*, /sys/class/net/wwan*),
// manages SIM state, network registration (VoLTE/5G-NR), active voice calls, SMS messaging,
// Indian ERSS (112) & global emergency lockscreen-bypass routing, and CAP/Cell-Broadcast alerts.
// Exposes a canonical framed IPC interface at `/run/nilos/telephony.sock`.

pub mod cell_broadcast;
pub mod emergency;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cell_broadcast::{CellBroadcastStore, IngestResult, StoredAlert, DEFAULT_CB_STORE_PATH};
use emergency::{
    classify_emergency_number, validate_emergency_route, EmergencyClassification,
    EmergencyRouteDecision,
};
use nilprotocol::{
    Frame, MessageType, TelephonyCallPayload, TelephonyDialPayload, TelephonyHangupPayload,
    TelephonySendSmsPayload, TelephonySmsPayload, TelephonyStatePayload,
};
use serde::{Deserialize, Serialize};

pub const TELEPHONY_SOCK_PATH: &str = "/run/nilos/telephony.sock";

// Custom IPC codes inside the reserved Telephony Service range (0x0400 - 0x04FF).
pub const MSG_TELEPHONY_CLASSIFY_NUMBER: u16 = 0x0410;
pub const MSG_TELEPHONY_EMERGENCY_DIAL: u16 = 0x0411;
pub const MSG_TELEPHONY_SET_LOCKSCREEN: u16 = 0x0412;
pub const MSG_TELEPHONY_INGEST_CELL_BROADCAST: u16 = 0x0413;
pub const MSG_TELEPHONY_GET_CELL_BROADCASTS: u16 = 0x0414;
pub const MSG_TELEPHONY_ACK_CELL_BROADCAST: u16 = 0x0415;
pub const MSG_TELEPHONY_JSON_RESPONSE: u16 = 0x041F;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassifyNumberRequest {
    pub number: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmergencyDialRequest {
    pub number: String,
    #[serde(default)]
    pub lockscreen_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmergencyDialResponse {
    pub call: TelephonyCallPayload,
    pub route: EmergencyRouteDecision,
    pub state: TelephonyStatePayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetLockscreenRequest {
    pub locked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockscreenStateResponse {
    pub lockscreen_active: bool,
    pub state: TelephonyStatePayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestCellBroadcastRequest {
    pub payload: String,
    #[serde(default)]
    pub now_unix: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetCellBroadcastsRequest {
    #[serde(default)]
    pub area_filter: Option<String>,
    #[serde(default)]
    pub now_unix: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AckCellBroadcastRequest {
    pub identifier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AckCellBroadcastResponse {
    pub identifier: String,
    pub acknowledged: bool,
}

#[derive(Debug, Clone)]
pub struct TelephonyManager {
    pub sim_ready: bool,
    pub carrier: String,
    pub phone_number: Option<String>,
    pub signal_bars: u8,
    pub radio_state: String,
    pub network_type: String,
    pub active_calls: Vec<TelephonyCallPayload>,
    pub sms_inbox: Vec<TelephonySmsPayload>,
    pub sms_outbox: Vec<TelephonySmsPayload>,
    pub is_hardware: bool,
    pub lockscreen_active: bool,
    pub emergency_route_log: Vec<EmergencyRouteDecision>,
    pub cb_store: CellBroadcastStore,
    next_call_seq: u64,
    next_sms_id: u64,
}

impl Default for TelephonyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TelephonyManager {
    pub fn new() -> Self {
        Self::create_with_cb_store(CellBroadcastStore::in_memory())
    }

    pub fn with_cb_store_path(cb_store_path: PathBuf) -> Self {
        Self::create_with_cb_store(CellBroadcastStore::load(cb_store_path))
    }

    fn create_with_cb_store(cb_store: CellBroadcastStore) -> Self {
        let (found, carrier, dev_path) = Self::detect_hardware_modem();
        let mut mgr = Self {
            sim_ready: true,
            carrier,
            phone_number: Some("+8801700000000".to_string()),
            signal_bars: 4,
            radio_state: "ready".to_string(),
            network_type: "VoLTE".to_string(),
            active_calls: Vec::new(),
            sms_inbox: Vec::new(),
            sms_outbox: Vec::new(),
            is_hardware: found,
            lockscreen_active: false,
            emergency_route_log: Vec::new(),
            cb_store,
            next_call_seq: 1,
            next_sms_id: 100,
        };

        if found {
            println!(
                "[telephonyd] Cellular hardware modem detected at: {}",
                dev_path
            );
        } else {
            println!("[telephonyd] Running in simulated/virtual modem profile for QEMU & testing");
        }

        // Preload sample welcome SMS
        mgr.sms_inbox.push(TelephonySmsPayload {
            id: 1,
            sender: "OnuronCare".to_string(),
            message: "Welcome to OnuronOS! VoLTE and emergency calling services are active."
                .to_string(),
            timestamp: now_secs(),
        });

        mgr
    }

    /// Scan Linux sysfs and dev nodes for cellular modems.
    pub fn detect_hardware_modem() -> (bool, String, String) {
        // Look for WWAN network interface
        let wwan_sysfs = Path::new("/sys/class/net");
        if wwan_sysfs.is_dir() {
            if let Ok(entries) = fs::read_dir(wwan_sysfs) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with("wwan") || name.starts_with("rmnet") {
                        return (
                            true,
                            "Cellular (WWAN)".to_string(),
                            format!("/dev/{}", name),
                        );
                    }
                }
            }
        }

        // Look for USB / serial modem tty nodes
        let dev_dir = Path::new("/dev");
        if dev_dir.is_dir() {
            if let Ok(entries) = fs::read_dir(dev_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with("cdc-wdm")
                        || name.starts_with("ttyUSB")
                        || name.starts_with("ttyACM")
                    {
                        return (
                            true,
                            "Cellular Modem".to_string(),
                            entry.path().to_string_lossy().to_string(),
                        );
                    }
                }
            }
        }

        // Clean baseband fallback
        (
            false,
            "Onuron Cellular".to_string(),
            "/dev/null".to_string(),
        )
    }

    pub fn get_state(&self) -> TelephonyStatePayload {
        TelephonyStatePayload {
            sim_ready: self.sim_ready,
            carrier: self.carrier.clone(),
            phone_number: self.phone_number.clone(),
            signal_bars: self.signal_bars,
            radio_state: self.radio_state.clone(),
            network_type: self.network_type.clone(),
            active_calls: self.active_calls.clone(),
            unread_sms_count: self.sms_inbox.len(),
            is_simulated: !self.is_hardware,
        }
    }

    pub fn is_radio_ready(&self) -> bool {
        self.sim_ready && (self.radio_state == "ready" || self.radio_state == "simulated")
    }

    pub fn set_lockscreen(&mut self, locked: bool) {
        self.lockscreen_active = locked;
    }

    pub fn classify_number(&self, number: &str) -> EmergencyClassification {
        classify_emergency_number(number)
    }

    pub fn dial(&mut self, number: &str) -> Result<TelephonyCallPayload, String> {
        self.dial_with_lockscreen(number, self.lockscreen_active)
            .map(|(call, _)| call)
    }

    pub fn dial_with_lockscreen(
        &mut self,
        number: &str,
        lockscreen_active: bool,
    ) -> Result<(TelephonyCallPayload, EmergencyRouteDecision), String> {
        let decision = validate_emergency_route(
            number,
            lockscreen_active,
            self.sim_ready,
            &self.radio_state,
            self.is_hardware,
        )?;

        let call_id = format!("call-{}", self.next_call_seq);
        self.next_call_seq += 1;

        let state = if decision.classification.is_emergency {
            if self.is_hardware {
                "emergency-active".to_string()
            } else {
                "emergency-simulated".to_string()
            }
        } else {
            "active".to_string()
        };

        let call = TelephonyCallPayload {
            call_id,
            remote_number: decision.classification.normalized_number.clone(),
            state,
            duration_secs: 0,
        };

        if decision.classification.is_emergency {
            self.emergency_route_log.push(decision.clone());
        }
        self.active_calls.push(call.clone());
        Ok((call, decision))
    }

    pub fn ingest_cell_broadcast(&mut self, raw_cap: &str) -> Result<IngestResult, String> {
        self.cb_store.ingest_raw_at(raw_cap, now_secs())
    }

    pub fn ingest_cell_broadcast_at(
        &mut self,
        raw_cap: &str,
        now_unix: u64,
    ) -> Result<IngestResult, String> {
        self.cb_store.ingest_raw_at(raw_cap, now_unix)
    }

    pub fn active_cell_broadcasts(
        &self,
        area_filter: Option<&str>,
        now_unix: Option<u64>,
    ) -> Vec<StoredAlert> {
        let ts = now_unix.unwrap_or_else(now_secs);
        match area_filter {
            Some(q) if !q.trim().is_empty() => self.cb_store.active_alerts_for_area(q, ts),
            _ => self.cb_store.active_alerts(ts),
        }
    }

    pub fn acknowledge_cell_broadcast(&mut self, identifier: &str) -> Result<bool, String> {
        self.cb_store.acknowledge(identifier)
    }

    pub fn hangup(&mut self, call_id: &str) -> Result<(), String> {
        let initial_len = self.active_calls.len();
        self.active_calls.retain(|c| c.call_id != call_id);
        if self.active_calls.len() < initial_len {
            Ok(())
        } else {
            Err(format!("Call ID '{}' not found", call_id))
        }
    }

    pub fn send_sms(
        &mut self,
        recipient: &str,
        message: &str,
    ) -> Result<TelephonySmsPayload, String> {
        if !self.is_radio_ready() {
            return Err("Radio not ready or SIM missing".to_string());
        }

        let recip = recipient.trim();
        if recip.is_empty() {
            return Err("Recipient cannot be empty".to_string());
        }

        let id = self.next_sms_id;
        self.next_sms_id += 1;

        let sms = TelephonySmsPayload {
            id,
            sender: self
                .phone_number
                .clone()
                .unwrap_or_else(|| "Self".to_string()),
            message: message.to_string(),
            timestamp: now_secs(),
        };

        self.sms_outbox.push(sms.clone());
        Ok(sms)
    }

    pub fn receive_sms(&mut self, sender: &str, message: &str) -> TelephonySmsPayload {
        let id = self.next_sms_id;
        self.next_sms_id += 1;

        let sms = TelephonySmsPayload {
            id,
            sender: sender.to_string(),
            message: message.to_string(),
            timestamp: now_secs(),
        };

        self.sms_inbox.push(sms.clone());
        sms
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Process standard 3GPP Hayes AT commands (TS 27.007) against the telephony subsystem.
pub fn process_at_command(manager: &mut TelephonyManager, command: &str) -> String {
    let cmd = command.trim();
    if cmd.eq_ignore_ascii_case("AT") {
        return "OK\r\n".to_string();
    }
    if cmd.eq_ignore_ascii_case("AT+CPIN?") {
        return if manager.sim_ready {
            "+CPIN: READY\r\n\r\nOK\r\n".to_string()
        } else {
            "+CPIN: SIM PIN\r\n\r\nOK\r\n".to_string()
        };
    }
    if cmd.eq_ignore_ascii_case("AT+CREG?") {
        return "+CREG: 0,1\r\n\r\nOK\r\n".to_string();
    }
    if cmd.eq_ignore_ascii_case("AT+CSQ") {
        let rssi = (manager.signal_bars as u32 * 31 / 4).min(31);
        return format!("+CSQ: {},99\r\n\r\nOK\r\n", rssi);
    }
    if cmd.eq_ignore_ascii_case("AT+COPS?") {
        return format!("+COPS: 0,0,\"{}\",7\r\n\r\nOK\r\n", manager.carrier);
    }
    if cmd.eq_ignore_ascii_case("AT+CSCB?") {
        // 3GPP TS 27.005 Cell Broadcast channels: ETWS (4352-4356) & NDMA Sachet/CMAS (4370-4399)
        return "+CSCB: 0,\"4352-4356,4370-4399\",\"0-15\"\r\n\r\nOK\r\n".to_string();
    }
    if cmd.starts_with("ATD") && cmd.ends_with(';') {
        let num = cmd[3..cmd.len() - 1].trim();
        match manager.dial(num) {
            Ok(_) => "OK\r\n".to_string(),
            Err(e) => format!("+CME ERROR: {}\r\n", e),
        }
    } else if cmd.eq_ignore_ascii_case("ATH") {
        if let Some(call) = manager.active_calls.first().cloned() {
            let _ = manager.hangup(&call.call_id);
        }
        "OK\r\n".to_string()
    } else if cmd.starts_with("AT+CMGS=") {
        let parts: Vec<&str> = cmd.splitn(2, '=').collect();
        if parts.len() == 2 {
            let recip = parts[1].trim().trim_matches('"');
            match manager.send_sms(recip, "AT Command SMS") {
                Ok(sms) => format!("+CMGS: {}\r\n\r\nOK\r\n", sms.id),
                Err(e) => format!("+CMS ERROR: {}\r\n", e),
            }
        } else {
            "ERROR\r\n".to_string()
        }
    } else {
        "ERROR\r\n".to_string()
    }
}

fn json_custom_frame<T: Serialize>(request_id: u64, payload: &T) -> Frame {
    Frame::with_json(
        MessageType::Custom(MSG_TELEPHONY_JSON_RESPONSE),
        request_id,
        payload,
    )
    .unwrap_or_else(|_| {
        Frame::new(
            MessageType::ErrorResponse,
            request_id,
            b"Serialization error".to_vec(),
        )
    })
}

/// Handle a single incoming client IPC frame.
pub fn handle_client_frame(manager: &mut TelephonyManager, frame: &Frame) -> Frame {
    let msg_type = MessageType::from(frame.message_type);
    match msg_type {
        MessageType::TelephonyGetState => {
            let state = manager.get_state();
            Frame::with_json(MessageType::TelephonyStateInfo, frame.request_id, &state)
                .unwrap_or_else(|_| {
                    Frame::new(
                        MessageType::ErrorResponse,
                        frame.request_id,
                        b"Serialization error".to_vec(),
                    )
                })
        }
        MessageType::TelephonyDial => match frame.parse_json::<TelephonyDialPayload>() {
            Ok(req) => match manager.dial(&req.number) {
                Ok(_) => {
                    let state = manager.get_state();
                    Frame::with_json(MessageType::TelephonyStateInfo, frame.request_id, &state)
                        .unwrap_or_else(|_| {
                            Frame::new(
                                MessageType::ErrorResponse,
                                frame.request_id,
                                b"Serialization error".to_vec(),
                            )
                        })
                }
                Err(e) => Frame::new(MessageType::ErrorResponse, frame.request_id, e.into_bytes()),
            },
            Err(e) => Frame::new(
                MessageType::ErrorResponse,
                frame.request_id,
                format!("Invalid dial request: {}", e).into_bytes(),
            ),
        },
        MessageType::TelephonyHangup => match frame.parse_json::<TelephonyHangupPayload>() {
            Ok(req) => match manager.hangup(&req.call_id) {
                Ok(_) => {
                    let state = manager.get_state();
                    Frame::with_json(MessageType::TelephonyStateInfo, frame.request_id, &state)
                        .unwrap_or_else(|_| {
                            Frame::new(
                                MessageType::ErrorResponse,
                                frame.request_id,
                                b"Serialization error".to_vec(),
                            )
                        })
                }
                Err(e) => Frame::new(MessageType::ErrorResponse, frame.request_id, e.into_bytes()),
            },
            Err(e) => Frame::new(
                MessageType::ErrorResponse,
                frame.request_id,
                format!("Invalid hangup request: {}", e).into_bytes(),
            ),
        },
        MessageType::TelephonySendSms => match frame.parse_json::<TelephonySendSmsPayload>() {
            Ok(req) => match manager.send_sms(&req.recipient, &req.message) {
                Ok(_) => {
                    let state = manager.get_state();
                    Frame::with_json(MessageType::TelephonyStateInfo, frame.request_id, &state)
                        .unwrap_or_else(|_| {
                            Frame::new(
                                MessageType::ErrorResponse,
                                frame.request_id,
                                b"Serialization error".to_vec(),
                            )
                        })
                }
                Err(e) => Frame::new(MessageType::ErrorResponse, frame.request_id, e.into_bytes()),
            },
            Err(e) => Frame::new(
                MessageType::ErrorResponse,
                frame.request_id,
                format!("Invalid SMS request: {}", e).into_bytes(),
            ),
        },
        MessageType::Ping => Frame::new(MessageType::Pong, frame.request_id, Vec::new()),
        MessageType::ServiceStatusRequest => {
            let simulated =
                !manager.is_hardware || !manager.sim_ready || manager.radio_state == "simulated";
            let payload = nilprotocol::ServiceStatusPayload {
                service_name: "telephonyd".to_string(),
                is_ready: true,
                is_simulated: simulated,
                backend_name: if !manager.is_hardware || manager.radio_state == "simulated" {
                    "simulated-baseband".to_string()
                } else {
                    "cellular-modem".to_string()
                },
                uptime_secs: 0,
                request_count: 1,
                last_error: None,
            };
            Frame::with_json(
                MessageType::ServiceStatusResponse,
                frame.request_id,
                &payload,
            )
            .unwrap_or_else(|_| {
                Frame::new(
                    MessageType::ErrorResponse,
                    frame.request_id,
                    b"encode error".to_vec(),
                )
            })
        }
        MessageType::Custom(MSG_TELEPHONY_CLASSIFY_NUMBER) => {
            match frame.parse_json::<ClassifyNumberRequest>() {
                Ok(req) => {
                    let classification = manager.classify_number(&req.number);
                    json_custom_frame(frame.request_id, &classification)
                }
                Err(e) => Frame::new(
                    MessageType::ErrorResponse,
                    frame.request_id,
                    format!("Invalid classify request: {}", e).into_bytes(),
                ),
            }
        }
        MessageType::Custom(MSG_TELEPHONY_EMERGENCY_DIAL) => {
            match frame.parse_json::<EmergencyDialRequest>() {
                Ok(req) => {
                    let locked = req.lockscreen_active.unwrap_or(manager.lockscreen_active);
                    match manager.dial_with_lockscreen(&req.number, locked) {
                        Ok((call, route)) => {
                            let resp = EmergencyDialResponse {
                                call,
                                route,
                                state: manager.get_state(),
                            };
                            json_custom_frame(frame.request_id, &resp)
                        }
                        Err(e) => {
                            Frame::new(MessageType::ErrorResponse, frame.request_id, e.into_bytes())
                        }
                    }
                }
                Err(e) => Frame::new(
                    MessageType::ErrorResponse,
                    frame.request_id,
                    format!("Invalid emergency dial request: {}", e).into_bytes(),
                ),
            }
        }
        MessageType::Custom(MSG_TELEPHONY_SET_LOCKSCREEN) => {
            match frame.parse_json::<SetLockscreenRequest>() {
                Ok(req) => {
                    manager.set_lockscreen(req.locked);
                    let resp = LockscreenStateResponse {
                        lockscreen_active: manager.lockscreen_active,
                        state: manager.get_state(),
                    };
                    json_custom_frame(frame.request_id, &resp)
                }
                Err(e) => Frame::new(
                    MessageType::ErrorResponse,
                    frame.request_id,
                    format!("Invalid lockscreen request: {}", e).into_bytes(),
                ),
            }
        }
        MessageType::Custom(MSG_TELEPHONY_INGEST_CELL_BROADCAST) => {
            let parsed = if let Ok(req) = frame.parse_json::<IngestCellBroadcastRequest>() {
                Ok((req.payload, req.now_unix))
            } else if let Ok(raw) = std::str::from_utf8(&frame.payload) {
                Ok((raw.to_string(), None))
            } else {
                Err("Invalid cell broadcast UTF-8 payload".to_string())
            };
            match parsed {
                Ok((raw_cap, ts)) => {
                    let res = match ts {
                        Some(unix) => manager.ingest_cell_broadcast_at(&raw_cap, unix),
                        None => manager.ingest_cell_broadcast(&raw_cap),
                    };
                    match res {
                        Ok(outcome) => json_custom_frame(frame.request_id, &outcome),
                        Err(e) => {
                            Frame::new(MessageType::ErrorResponse, frame.request_id, e.into_bytes())
                        }
                    }
                }
                Err(e) => Frame::new(MessageType::ErrorResponse, frame.request_id, e.into_bytes()),
            }
        }
        MessageType::Custom(MSG_TELEPHONY_GET_CELL_BROADCASTS) => {
            let req = if frame.payload.is_empty() {
                Ok(GetCellBroadcastsRequest {
                    area_filter: None,
                    now_unix: None,
                })
            } else {
                frame.parse_json::<GetCellBroadcastsRequest>()
            };
            match req {
                Ok(q) => {
                    let alerts =
                        manager.active_cell_broadcasts(q.area_filter.as_deref(), q.now_unix);
                    json_custom_frame(frame.request_id, &alerts)
                }
                Err(e) => Frame::new(
                    MessageType::ErrorResponse,
                    frame.request_id,
                    format!("Invalid cell broadcast query: {}", e).into_bytes(),
                ),
            }
        }
        MessageType::Custom(MSG_TELEPHONY_ACK_CELL_BROADCAST) => {
            match frame.parse_json::<AckCellBroadcastRequest>() {
                Ok(req) => match manager.acknowledge_cell_broadcast(&req.identifier) {
                    Ok(acknowledged) => {
                        let resp = AckCellBroadcastResponse {
                            identifier: req.identifier,
                            acknowledged,
                        };
                        json_custom_frame(frame.request_id, &resp)
                    }
                    Err(e) => {
                        Frame::new(MessageType::ErrorResponse, frame.request_id, e.into_bytes())
                    }
                },
                Err(e) => Frame::new(
                    MessageType::ErrorResponse,
                    frame.request_id,
                    format!("Invalid ack request: {}", e).into_bytes(),
                ),
            }
        }
        _ => Frame::new(
            MessageType::ErrorResponse,
            frame.request_id,
            b"Unsupported message type".to_vec(),
        ),
    }
}

#[cfg(unix)]
fn run_unix_socket_server(manager: Arc<Mutex<TelephonyManager>>, sock_path: PathBuf) {
    let listener = match nilsd::first_listener_or_bind(&sock_path.to_string_lossy()) {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "[telephonyd] [ FAIL ] cannot listen on {}: {}",
                sock_path.display(),
                e
            );
            return;
        }
    };

    println!(
        "[telephonyd] Listening for IPC connections on {}",
        sock_path.display()
    );
    let ready_path = sock_path.to_string_lossy();
    let _ = nilsd::notify_ready("telephonyd", Some(&ready_path));

    let policy = nilsd::auth::load_default_policy();
    for stream in listener.incoming() {
        match stream {
            Ok(mut sock) => {
                if !nilsd::auth::authorize_stream(&policy, "telephonyd", &sock) {
                    continue;
                }
                let mgr = Arc::clone(&manager);
                thread::spawn(move || {
                    while let Ok(frame) = nilprotocol::read_frame(&mut sock) {
                        let mut locked = mgr.lock().unwrap();
                        let reply = handle_client_frame(&mut locked, &frame);
                        drop(locked);
                        if nilprotocol::write_frame(&mut sock, &reply).is_err() {
                            break;
                        }
                    }
                });
            }
            Err(e) => {
                eprintln!("[telephonyd] Error accepting connection: {}", e);
            }
        }
    }
}

fn main() {
    println!("=========================================================");
    println!("        OnuronOS Cellular Telephony Daemon (telephonyd)  ");
    println!("=========================================================");

    let _manager = Arc::new(Mutex::new(TelephonyManager::with_cb_store_path(
        PathBuf::from(DEFAULT_CB_STORE_PATH),
    )));

    #[cfg(unix)]
    {
        // Env override mirrors powerd/netd: integration tests start a real
        // telephonyd on a private socket. Only the address changes.
        let sock_path = std::env::var("ONURON_TELEPHONY_SOCKET")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(TELEPHONY_SOCK_PATH));
        let mgr = Arc::clone(&_manager);
        thread::spawn(move || {
            run_unix_socket_server(mgr, sock_path);
        });
    }

    let _ = nilsd::notify_ready("telephonyd", Some(TELEPHONY_SOCK_PATH));
    println!("[telephonyd] Cellular telephony service ready.");

    loop {
        thread::sleep(Duration::from_secs(60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_telephony_dial_and_hangup() {
        let mut mgr = TelephonyManager::new();
        assert_eq!(mgr.active_calls.len(), 0);

        let call = mgr.dial("+18005550199").expect("dial call");
        assert_eq!(call.remote_number, "+18005550199");
        assert_eq!(mgr.active_calls.len(), 1);

        assert!(mgr.hangup(&call.call_id).is_ok());
        assert_eq!(mgr.active_calls.len(), 0);
    }

    #[test]
    fn test_telephony_sms_dispatch() {
        let mut mgr = TelephonyManager::new();
        let initial_inbox = mgr.sms_inbox.len();

        let sent = mgr
            .send_sms("+18005550199", "Test alert")
            .expect("send sms");
        assert_eq!(sent.message, "Test alert");
        assert_eq!(mgr.sms_outbox.len(), 1);

        let received = mgr.receive_sms("+18005550199", "Incoming reply");
        assert_eq!(received.message, "Incoming reply");
        assert_eq!(mgr.sms_inbox.len(), initial_inbox + 1);
    }

    #[test]
    fn test_handle_client_frame() {
        let mut mgr = TelephonyManager::new();
        let frame = Frame::new(MessageType::TelephonyGetState, 42, Vec::new());
        let reply = handle_client_frame(&mut mgr, &frame);

        assert_eq!(
            reply.message_type,
            u16::from(MessageType::TelephonyStateInfo)
        );
        assert_eq!(reply.request_id, 42);

        let state: TelephonyStatePayload = reply.parse_json().expect("parse payload");
        assert!(state.sim_ready);
        assert_eq!(state.signal_bars, 4);
    }

    #[test]
    fn test_process_at_command() {
        let mut mgr = TelephonyManager::new();

        // AT ping
        assert_eq!(process_at_command(&mut mgr, "AT"), "OK\r\n");

        // AT+CPIN?
        assert_eq!(
            process_at_command(&mut mgr, "AT+CPIN?"),
            "+CPIN: READY\r\n\r\nOK\r\n"
        );

        // AT+CREG?
        assert_eq!(
            process_at_command(&mut mgr, "AT+CREG?"),
            "+CREG: 0,1\r\n\r\nOK\r\n"
        );

        // AT+CSQ
        let csq = process_at_command(&mut mgr, "AT+CSQ");
        assert!(csq.starts_with("+CSQ:"));
        assert!(csq.ends_with("OK\r\n"));

        // AT+COPS?
        let cops = process_at_command(&mut mgr, "AT+COPS?");
        assert!(cops.contains("+COPS: 0,0,"));

        // ATD dial
        let dial_resp = process_at_command(&mut mgr, "ATD+18005550199;");
        assert_eq!(dial_resp, "OK\r\n");
        assert_eq!(mgr.active_calls.len(), 1);

        // ATH hangup
        let hangup_resp = process_at_command(&mut mgr, "ATH");
        assert_eq!(hangup_resp, "OK\r\n");
        assert_eq!(mgr.active_calls.len(), 0);

        // AT+CMGS SMS
        let sms_resp = process_at_command(&mut mgr, "AT+CMGS=\"+18005550199\"");
        assert!(sms_resp.starts_with("+CMGS:"));
        assert!(sms_resp.ends_with("OK\r\n"));

        // ServiceStatusRequest
        let status_req = Frame::new(MessageType::ServiceStatusRequest, 88, vec![]);
        let status_resp = handle_client_frame(&mut mgr, &status_req);
        assert_eq!(
            status_resp.message_type,
            u16::from(MessageType::ServiceStatusResponse)
        );
        let status: nilprotocol::ServiceStatusPayload = status_resp.parse_json().unwrap();
        assert_eq!(status.service_name, "telephonyd");
        assert!(status.is_ready);
        if !mgr.is_hardware {
            assert!(status.is_simulated);
            assert_eq!(status.backend_name, "simulated-baseband");
        }

        // AT+CSCB? Cell Broadcast channels
        let cscb = process_at_command(&mut mgr, "AT+CSCB?");
        assert!(cscb.contains("4370-4399"));
        assert!(cscb.ends_with("OK\r\n"));
    }

    #[test]
    fn test_lockscreen_bypass_emergency_routing_ipc_and_at() {
        let mut mgr = TelephonyManager::new();
        mgr.is_hardware = false;

        // Lock the device via IPC
        let lock_req = Frame::with_json(
            MessageType::Custom(MSG_TELEPHONY_SET_LOCKSCREEN),
            101,
            &SetLockscreenRequest { locked: true },
        )
        .unwrap();
        let lock_resp = handle_client_frame(&mut mgr, &lock_req);
        assert_eq!(lock_resp.message_type, MSG_TELEPHONY_JSON_RESPONSE);
        let lock_state: LockscreenStateResponse = lock_resp.parse_json().unwrap();
        assert!(lock_state.lockscreen_active);

        // Standard dial must be blocked while lockscreen is active
        let blocked_req = Frame::with_json(
            MessageType::TelephonyDial,
            102,
            &TelephonyDialPayload {
                number: "+919876543210".to_string(),
            },
        )
        .unwrap();
        let blocked_resp = handle_client_frame(&mut mgr, &blocked_req);
        assert_eq!(
            blocked_resp.message_type,
            u16::from(MessageType::ErrorResponse)
        );
        assert!(String::from_utf8_lossy(&blocked_resp.payload).contains("Lockscreen active"));

        // Indian ERSS 112 dial bypasses lockscreen even without a SIM
        mgr.sim_ready = false;
        let erss_req = Frame::with_json(
            MessageType::Custom(MSG_TELEPHONY_EMERGENCY_DIAL),
            103,
            &EmergencyDialRequest {
                number: "112".to_string(),
                lockscreen_active: Some(true),
            },
        )
        .unwrap();
        let erss_resp = handle_client_frame(&mut mgr, &erss_req);
        assert_eq!(erss_resp.message_type, MSG_TELEPHONY_JSON_RESPONSE);
        let erss_dial: EmergencyDialResponse = erss_resp.parse_json().unwrap();
        assert_eq!(erss_dial.call.remote_number, "112");
        assert_eq!(erss_dial.call.state, "emergency-simulated");
        assert!(erss_dial.route.lockscreen_bypassed);
        assert!(erss_dial.route.sim_bypassed);
        assert!(erss_dial.route.is_simulated);
        assert_eq!(erss_dial.route.at_dial_command, "ATD112;");

        // ATD911; while locked also succeeds
        assert_eq!(process_at_command(&mut mgr, "ATD911;"), "OK\r\n");
        assert_eq!(mgr.emergency_route_log.len(), 2);

        // Classify global 999 / 110 via IPC
        let cls_req = Frame::with_json(
            MessageType::Custom(MSG_TELEPHONY_CLASSIFY_NUMBER),
            104,
            &ClassifyNumberRequest {
                number: "999".to_string(),
            },
        )
        .unwrap();
        let cls_resp = handle_client_frame(&mut mgr, &cls_req);
        let cls: EmergencyClassification = cls_resp.parse_json().unwrap();
        assert!(cls.is_emergency);
        assert!(cls.bypass_lockscreen);
    }

    #[test]
    fn test_cell_broadcast_ipc_ingest_query_and_ack() {
        let dir = std::env::temp_dir().join(format!("onuron_telephonyd_cb_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store_path = dir.join("cb.json");

        let mut mgr = TelephonyManager::with_cb_store_path(store_path.clone());
        let cap_xml = r#"<alert xmlns="urn:oasis:names:tc:emergency:cap:1.2">
            <identifier>NDMA-WB-2026-009</identifier>
            <sender>sachet@ndma.gov.in</sender>
            <sent>2026-12-02T10:00:00+05:30</sent>
            <status>Actual</status>
            <msgType>Alert</msgType>
            <info>
                <language>en-IN</language>
                <event>Coastal Flood Alert</event>
                <urgency>Immediate</urgency>
                <severity>Severe</severity>
                <certainty>Likely</certainty>
                <expires>2026-12-02T16:00:00+05:30</expires>
                <headline>High Tide Surge Warning</headline>
                <area>
                    <areaDesc>South 24 Parganas, West Bengal</areaDesc>
                </area>
            </info>
        </alert>"#;

        let active_ts =
            cell_broadcast::parse_iso8601_to_unix_secs("2026-12-02T11:00:00+05:30").unwrap();

        let ingest_req = Frame::with_json(
            MessageType::Custom(MSG_TELEPHONY_INGEST_CELL_BROADCAST),
            201,
            &IngestCellBroadcastRequest {
                payload: cap_xml.to_string(),
                now_unix: Some(active_ts),
            },
        )
        .unwrap();
        let ingest_resp = handle_client_frame(&mut mgr, &ingest_req);
        assert_eq!(ingest_resp.message_type, MSG_TELEPHONY_JSON_RESPONSE);
        let res: IngestResult = ingest_resp.parse_json().unwrap();
        assert_eq!(res.status, cell_broadcast::IngestStatus::Accepted);
        assert_eq!(res.cbs_channel, 4373);

        // Query filtered by district
        let query_req = Frame::with_json(
            MessageType::Custom(MSG_TELEPHONY_GET_CELL_BROADCASTS),
            202,
            &GetCellBroadcastsRequest {
                area_filter: Some("South 24 Parganas".to_string()),
                now_unix: Some(active_ts),
            },
        )
        .unwrap();
        let query_resp = handle_client_frame(&mut mgr, &query_req);
        let alerts: Vec<StoredAlert> = query_resp.parse_json().unwrap();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].alert.identifier, "NDMA-WB-2026-009");

        // Acknowledge alert
        let ack_req = Frame::with_json(
            MessageType::Custom(MSG_TELEPHONY_ACK_CELL_BROADCAST),
            203,
            &AckCellBroadcastRequest {
                identifier: "NDMA-WB-2026-009".to_string(),
            },
        )
        .unwrap();
        let ack_resp = handle_client_frame(&mut mgr, &ack_req);
        let ack: AckCellBroadcastResponse = ack_resp.parse_json().unwrap();
        assert!(ack.acknowledged);

        // Verify persisted on disk
        let mgr_reloaded = TelephonyManager::with_cb_store_path(store_path);
        let persisted = mgr_reloaded.active_cell_broadcasts(None, Some(active_ts));
        assert_eq!(persisted.len(), 1);
        assert!(persisted[0].acknowledged);

        let _ = fs::remove_dir_all(&dir);
    }
}
