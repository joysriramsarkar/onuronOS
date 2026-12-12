// services/nilsr/src/main.rs — Accessibility Screen Reader (nilsr)
// Listens for accessibility focus and tree changes from NilUI and applications,
// translates visual elements, roles, and icons into spoken descriptions (Bangla & English).
// IPC: nilprotocol frames on /run/nilos/sr.sock (see the SR_* message types).

use nilprotocol::{Frame, MessageType};

use std::collections::{BinaryHeap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SR_SOCK_PATH: &str = "/run/nilos/sr.sock";

/// nilttsd socket (speech playback). Overridable for tests that run
/// a fake TTS server on a private socket.
pub const TTS_SOCK_PATH: &str = "/run/nilos/tts.sock";
pub const TTS_SOCK_ENV: &str = "ONURON_TTS_SOCKET";

/// Socket path of the TTS daemon, honoring the test override.
pub fn tts_socket_path() -> String {
    std::env::var(TTS_SOCK_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| TTS_SOCK_PATH.to_string())
}

/// Speak one announcement through nilttsd (`TtsSpeak` 0x1401 ->
/// `TtsSpeakResult` 0x1402). Returns `true` only when nilttsd
/// accepted the request and reported success; any failure (no
/// daemon, timeout, refusal) is `false` — speech is never faked.
#[cfg(unix)]
pub fn speak_via_tts(text: &str, lang: &str, socket_path: &str) -> bool {
    use std::os::unix::net::UnixStream;

    let mut stream = match UnixStream::connect(socket_path) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let payload = serde_json::json!({
        "text": text,
        "lang": lang,
        "pitch": 1.0,
        "speed": 1.0,
    });
    let req = match Frame::with_json(MessageType::TtsSpeak, 1, &payload) {
        Ok(f) => f,
        Err(_) => return false,
    };
    if nilprotocol::write_frame(&mut stream, &req).is_err() {
        return false;
    }
    let resp = match nilprotocol::read_frame(&mut stream) {
        Ok(f) => f,
        Err(_) => return false,
    };
    if resp.message_type != u16::from(MessageType::TtsSpeakResult) {
        return false;
    }
    match resp.parse_json::<serde_json::Value>() {
        Ok(v) => v.get("success").and_then(|s| s.as_bool()) == Some(true),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
pub fn speak_via_tts(_text: &str, _lang: &str, _socket_path: &str) -> bool {
    false
}

/// Speak an announcement on a detached thread so IPC handlers never
/// stall on synthesis. Playback failures are logged, not hidden;
/// in-flight speech is not cancellable (the TTS protocol has no
/// cancel), including for `Interrupt` announcements that clear the
/// queue.
pub fn speak_async(item: AnnouncementItem) {
    std::thread::spawn(move || {
        let sock = tts_socket_path();
        if !speak_via_tts(&item.text, &item.lang, &sock) {
            eprintln!(
                "[nilsr] announcement not spoken (nilttsd unreachable or refused on {sock}): {:?}",
                item.text
            );
        }
    });
}

// Message types (protocol 0x1000 range; MessageType::Sr* in nilprotocol).
pub const SR_ANNOUNCE: u16 = 0x1001;
pub const SR_NEXT: u16 = 0x1002;
pub const SR_FOCUS: u16 = 0x1003;
pub const SR_EXPAND_ICONS: u16 = 0x1004;
pub const SR_STATUS: u16 = 0x1005;
pub const SR_ANNOUNCEMENT: u16 = 0x1006;
pub const SR_STATUS_INFO: u16 = 0x1007;
pub const SR_EXPANDED_TEXT: u16 = 0x1008;

// Wire payloads live in nilprotocol (shared with runtime/nilsr).
pub use nilprotocol::{
    AccessibilityNode, AnnouncementItem, AnnouncementPriority, SrAnnounceRequest, SrExpandRequest,
    SrExpandedText, SrFocusRequest, SrStatusInfo,
};

/// Translates standard mobile icons and emoji symbols to spoken labels
pub fn expand_icons_to_words(text: &str, lang: &str) -> String {
    let mut map: HashMap<&str, (&str, &str)> = HashMap::new();
    // (emoji, (Bangla, English))
    map.insert("📞", ("ফোন", "Phone"));
    map.insert("💬", ("বার্তা", "Messages"));
    map.insert("📷", ("ক্যামেরা", "Camera"));
    map.insert("⚙️", ("সেটিংস", "Settings"));
    map.insert("🎵", ("গান", "Music"));
    map.insert("📁", ("ফাইল", "Files"));
    map.insert("📝", ("নোট", "Notes"));
    map.insert("🌐", ("ব্রাউজার", "Browser"));
    map.insert("🧮", ("ক্যালকুলেটর", "Calculator"));
    map.insert("🕒", ("ঘড়ি", "Clock"));
    map.insert("🔋", ("ব্যাটারি", "Battery"));
    map.insert("📶", ("নেটওয়ার্ক", "Network"));
    map.insert("🔒", ("লক", "Lock"));
    map.insert("🛡️", ("নিরাপত্তা", "Security"));
    map.insert("🔙", ("পিছনে", "Back"));
    map.insert("🏠", ("হোম", "Home"));
    map.insert("▶️", ("চালান", "Play"));
    map.insert("⏸️", ("বিরতি", "Pause"));
    map.insert("⏹️", ("থামুন", "Stop"));
    map.insert("🔍", ("অনুসন্ধান", "Search"));
    map.insert("❌", ("বন্ধ", "Close"));
    map.insert("➕", ("যোগ", "Plus"));
    map.insert("➖", ("বিয়োগ", "Minus"));

    let mut result = text.to_string();
    for (icon, (bn, en)) in map {
        let replacement = if lang == "en" { en } else { bn };
        result = result.replace(icon, replacement);
    }
    result.trim().to_string()
}

/// Formats an accessibility node into a natural spoken announcement
pub fn format_node_announcement(node: &AccessibilityNode, lang: &str) -> String {
    let clean_label = expand_icons_to_words(&node.label, lang);
    let is_bn = lang != "en";

    let role_desc = match node.role.as_str() {
        "button" => {
            if is_bn {
                "বোতাম"
            } else {
                "button"
            }
        }
        "checkbox" => {
            let state = match node.checked {
                Some(true) => {
                    if is_bn {
                        "টিক দেওয়া"
                    } else {
                        "checked"
                    }
                }
                Some(false) => {
                    if is_bn {
                        "টিক ছাড়া"
                    } else {
                        "unchecked"
                    }
                }
                None => "",
            };
            return if is_bn {
                format!("{} চেকবাক্স, {}", clean_label, state)
            } else {
                format!("{}, checkbox, {}", clean_label, state)
            };
        }
        "slider" => {
            let val = node.value.as_deref().unwrap_or("");
            return if is_bn {
                format!("{} স্লাইডার, মান {}", clean_label, val)
            } else {
                format!("{} slider, value {}", clean_label, val)
            };
        }
        "heading" => {
            if is_bn {
                "শিরোনাম"
            } else {
                "heading"
            }
        }
        "input" => {
            if is_bn {
                "ইনপুট ক্ষেত্র"
            } else {
                "edit text"
            }
        }
        _ => "",
    };

    let mut parts = Vec::new();
    if !clean_label.is_empty() {
        parts.push(clean_label);
    }
    if !role_desc.is_empty() {
        parts.push(role_desc.to_string());
    }
    if let Some(ref val) = node.value {
        if !val.is_empty() && node.role != "slider" {
            parts.push(val.clone());
        }
    }
    if let Some(ref hint) = node.hint {
        if !hint.is_empty() {
            parts.push(hint.clone());
        }
    }

    parts.join(", ")
}

pub struct ScreenReaderState {
    pub queue: BinaryHeap<AnnouncementItem>,
    pub order_counter: u64,
    pub current_lang: String,
    pub enabled: bool,
    pub history: Vec<String>,
}

pub struct ScreenReaderService {
    pub state: Arc<Mutex<ScreenReaderState>>,
}

impl Default for ScreenReaderService {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenReaderService {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ScreenReaderState {
                queue: BinaryHeap::new(),
                order_counter: 0,
                current_lang: "bn".to_string(),
                enabled: true,
                history: Vec::new(),
            })),
        }
    }

    pub fn post_announcement(&self, text: &str, priority: AnnouncementPriority) {
        let item = {
            let mut st = self.state.lock().unwrap();
            if !st.enabled {
                return;
            }

            let order = st.order_counter;
            st.order_counter += 1;
            let lang = st.current_lang.clone();

            if priority == AnnouncementPriority::Interrupt {
                st.queue.clear();
            }

            let item = AnnouncementItem {
                priority,
                order,
                text: text.to_string(),
                lang,
            };
            st.queue.push(item.clone());
            item
        };
        // Playback through nilttsd, off-thread so the caller's IPC
        // handler never waits on synthesis.
        speak_async(item);
    }

    pub fn on_focus_node(&self, node: &AccessibilityNode) {
        let lang = {
            let st = self.state.lock().unwrap();
            st.current_lang.clone()
        };
        let announcement = format_node_announcement(node, &lang);
        self.post_announcement(&announcement, AnnouncementPriority::Assertive);
    }

    pub fn pop_next_announcement(&self) -> Option<AnnouncementItem> {
        let mut st = self.state.lock().unwrap();
        let item = st.queue.pop();
        if let Some(ref it) = item {
            st.history.push(it.text.clone());
        }
        item
    }

    /// Answer one framed IPC request. Pure enough to unit-test without a socket.
    pub fn handle_frame(&self, frame: &Frame) -> Frame {
        match MessageType::from(frame.message_type) {
            MessageType::Ping => Frame::new(MessageType::Pong, frame.request_id, b"pong".to_vec()),
            MessageType::SrAnnounce => match frame.parse_json::<SrAnnounceRequest>() {
                Ok(req) => {
                    let priority = req.priority.unwrap_or(AnnouncementPriority::Polite);
                    self.post_announcement(&req.text, priority);
                    nilsd::ipc::json_frame(
                        u16::from(MessageType::SrStatusInfo),
                        frame.request_id,
                        &self.status_info(),
                    )
                }
                Err(e) => nilsd::ipc::error_frame(
                    frame.request_id,
                    format!("invalid announce payload: {e}"),
                ),
            },
            MessageType::SrFocus => match frame.parse_json::<SrFocusRequest>() {
                Ok(req) => {
                    self.on_focus_node(&req.node);
                    nilsd::ipc::json_frame(
                        u16::from(MessageType::SrStatusInfo),
                        frame.request_id,
                        &self.status_info(),
                    )
                }
                Err(e) => {
                    nilsd::ipc::error_frame(frame.request_id, format!("invalid focus payload: {e}"))
                }
            },
            MessageType::SrNext => nilsd::ipc::json_frame(
                u16::from(MessageType::SrAnnouncement),
                frame.request_id,
                &self.pop_next_announcement(),
            ),
            MessageType::SrExpandIcons => match frame.parse_json::<SrExpandRequest>() {
                Ok(req) => {
                    let lang = req.lang.unwrap_or_else(|| self.current_lang());
                    let text = expand_icons_to_words(&req.text, &lang);
                    nilsd::ipc::json_frame(
                        u16::from(MessageType::SrExpandedText),
                        frame.request_id,
                        &SrExpandedText { text },
                    )
                }
                Err(e) => nilsd::ipc::error_frame(
                    frame.request_id,
                    format!("invalid expand payload: {e}"),
                ),
            },
            MessageType::SrStatus | MessageType::ServiceStatusRequest => nilsd::ipc::json_frame(
                u16::from(MessageType::SrStatusInfo),
                frame.request_id,
                &self.status_info(),
            ),
            other => nilsd::ipc::error_frame(
                frame.request_id,
                format!("unknown nilsr message type {:#06x}", u16::from(other)),
            ),
        }
    }

    pub fn status_info(&self) -> SrStatusInfo {
        let st = self.state.lock().unwrap();
        SrStatusInfo {
            enabled: st.enabled,
            queued: st.queue.len(),
            history_len: st.history.len(),
            lang: st.current_lang.clone(),
            is_simulated: false,
        }
    }

    fn current_lang(&self) -> String {
        self.state.lock().unwrap().current_lang.clone()
    }
}

fn main() {
    let _ = nilsd::notify_ready("nilsr", None);
    println!("[nilsr] Accessibility Screen Reader service starting...");
    let sr = Arc::new(ScreenReaderService::new());

    // Initial greeting announcement
    let initial_node = AccessibilityNode {
        id: 1,
        role: "heading".to_string(),
        label: "🛡️ অনুরুণ ওএস প্রস্তুত".to_string(),
        hint: None,
        value: None,
        focused: true,
        checked: None,
    };

    sr.on_focus_node(&initial_node);

    #[cfg(unix)]
    {
        let svc = Arc::clone(&sr);
        let sock_path = std::env::var("ONURON_SR_SOCKET")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| SR_SOCK_PATH.to_string());
        std::thread::spawn(move || {
            nilsd::ipc::serve("nilsr", &sock_path, move |frame| svc.handle_frame(frame))
        });
    }

    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_expand_icons_bangla_and_english() {
        let raw = "📞 কল করুন ⚙️ সেটিংস";
        let bn = expand_icons_to_words(raw, "bn");
        assert_eq!(bn, "ফোন কল করুন সেটিংস সেটিংস");

        let en = expand_icons_to_words("📷 Take photo", "en");
        assert_eq!(en, "Camera Take photo");
    }

    #[test]
    fn test_format_node_announcement_button_and_checkbox() {
        let btn = AccessibilityNode {
            id: 10,
            role: "button".to_string(),
            label: "জমা দিন".to_string(),
            hint: Some("ট্যাপ করুন".to_string()),
            value: None,
            focused: true,
            checked: None,
        };
        let ann = format_node_announcement(&btn, "bn");
        assert_eq!(ann, "জমা দিন, বোতাম, ট্যাপ করুন");

        let chk = AccessibilityNode {
            id: 11,
            role: "checkbox".to_string(),
            label: "ডার্ক মোড".to_string(),
            hint: None,
            value: None,
            focused: false,
            checked: Some(true),
        };
        let ann_chk = format_node_announcement(&chk, "bn");
        assert_eq!(ann_chk, "ডার্ক মোড চেকবাক্স, টিক দেওয়া");
    }

    #[test]
    fn test_announcement_priority_queue() {
        let sr = ScreenReaderService::new();
        sr.post_announcement("নিম্ন বার্তা ১", AnnouncementPriority::Polite);
        sr.post_announcement("জরুরি সতর্কতা", AnnouncementPriority::Assertive);
        sr.post_announcement("তাত্ক্ষণিক ইন্টারাপ্ট", AnnouncementPriority::Interrupt);

        // Interrupt clears previous and is highest priority
        let first = sr.pop_next_announcement().expect("Item");
        assert_eq!(first.text, "তাত্ক্ষণিক ইন্টারাপ্ট");
        assert_eq!(first.priority, AnnouncementPriority::Interrupt);

        // Queue was cleared by Interrupt, so next should be None
        assert!(sr.pop_next_announcement().is_none());
    }
}

#[cfg(test)]
mod ipc_tests {
    use super::*;

    #[test]
    fn announce_then_next_round_trips_over_frames() {
        let svc = ScreenReaderService::new();
        let req = SrAnnounceRequest {
            text: "নমস্কার".to_string(),
            priority: Some(AnnouncementPriority::Interrupt),
        };
        let frame = Frame::with_json(SR_ANNOUNCE, 7, &req).unwrap();
        let resp = svc.handle_frame(&frame);
        assert_eq!(resp.message_type, SR_STATUS_INFO);
        assert_eq!(resp.request_id, 7);

        let next = svc.handle_frame(&Frame::new(SR_NEXT, 8, Vec::new()));
        let item: Option<AnnouncementItem> = next.parse_json().unwrap();
        assert_eq!(item.expect("queued announcement").text, "নমস্কার");
    }

    /// Fake nilttsd: accept one connection, verify the TtsSpeak
    /// frame (0x1401) carries our text/lang, reply success. This is
    /// the playback path `post_announcement` feeds via
    /// `speak_async`; here the synchronous core is driven against
    /// the real socket so delivery is proven, not assumed.
    #[cfg(unix)]
    #[test]
    fn speak_via_tts_round_trips_against_a_fake_ttsd() {
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("nilsr-tts-test-{}", std::process::id()));
        let sock = dir.join("tts.sock");
        let _ = std::fs::remove_file(&sock);
        std::fs::create_dir_all(&dir).unwrap();
        let listener = UnixListener::bind(&sock).unwrap();
        let text = "নমস্কার বিশ্ব".to_string();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let frame = nilprotocol::read_frame(&mut conn).unwrap();
            assert_eq!(frame.message_type, u16::from(MessageType::TtsSpeak));
            let payload: serde_json::Value = frame.parse_json().unwrap();
            assert_eq!(payload["text"], serde_json::Value::String(text.clone()));
            assert_eq!(payload["lang"], "bn");
            let reply = Frame::with_json(
                MessageType::TtsSpeakResult,
                frame.request_id,
                &serde_json::json!({
                    "success": true,
                    "phonemes": [],
                    "sample_count": 0,
                    "duration_ms": 0,
                    "wav_path": null,
                }),
            )
            .unwrap();
            nilprotocol::write_frame(&mut conn, &reply).unwrap();
        });
        assert!(speak_via_tts("নমস্কার বিশ্ব", "bn", sock.to_str().unwrap()));
        server.join().unwrap();
        let _ = std::fs::remove_file(&sock);
    }

    #[test]
    fn speak_via_tts_reports_absence_honestly() {
        let absent = std::env::temp_dir().join("nilsr-tts-absent-no-such-socket.sock");
        assert!(!speak_via_tts("hello", "en", absent.to_str().unwrap()));
    }

    #[test]
    fn malformed_payload_is_an_error_frame_not_a_panic() {
        let svc = ScreenReaderService::new();
        let resp = svc.handle_frame(&Frame::new(SR_ANNOUNCE, 9, b"{not json".to_vec()));
        assert_eq!(resp.message_type, u16::from(MessageType::ErrorResponse));
        assert_eq!(resp.request_id, 9);
    }
}
