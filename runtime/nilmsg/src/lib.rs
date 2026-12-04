// runtime/nilmsg — OnuronOS Matrix messaging client.
//
// One job: put an `m.text` message into a Matrix room over the open
// client-server API (https://spec.matrix.org/). It is deliberately small and
// explicit about what it needs:
//
//   ONURON_MATRIX_HOMESERVER  e.g. https://matrix.org
//   ONURON_MATRIX_TOKEN       a user/application access token
//   ONURON_MATRIX_ROOM        room id, e.g. !abc123:matrix.org
//
// Nothing is invented: without an access token the send fails with the name of
// the missing setting, and an HTTP failure (401/403/404/...) is reported with
// the server's own reason rather than a synthetic "sent" result.
//
// The native NilLang side reaches this crate through one host binding
// (`matrix.send`), so a `.nil` app never gets a generic HTTP socket: it can
// only ask the host to post a text message to the room the host allows
// (see docs/adr/0014-nil-native-capabilities.md).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const ENV_HOMESERVER: &str = "ONURON_MATRIX_HOMESERVER";
pub const ENV_TOKEN: &str = "ONURON_MATRIX_TOKEN";
pub const ENV_ROOM: &str = "ONURON_MATRIX_ROOM";

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ERROR_BODY: usize = 2 * 1024;

/// Everything needed to post into one room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixConfig {
    pub homeserver: String,
    pub access_token: String,
    pub room_id: String,
}

impl MatrixConfig {
    /// Build a config from already-known values (no environment access, so
    /// callers and tests stay explicit).
    pub fn from_values(homeserver: &str, access_token: &str, room_id: &str) -> Result<Self, String> {
        let homeserver = homeserver.trim().trim_end_matches('/').to_string();
        let access_token = access_token.trim().to_string();
        let room_id = room_id.trim().to_string();

        if homeserver.is_empty() {
            return Err(format!("{ENV_HOMESERVER} সেট করা নেই"));
        }
        if !(homeserver.starts_with("http://") || homeserver.starts_with("https://")) {
            return Err(format!(
                "{ENV_HOMESERVER} অবশ্যই http:// বা https:// দিয়ে শুরু হতে হবে"
            ));
        }
        if access_token.is_empty() {
            return Err(format!("{ENV_TOKEN} সেট করা নেই"));
        }
        if room_id.is_empty() {
            return Err(format!("{ENV_ROOM} সেট করা নেই"));
        }
        if !room_id.starts_with('!') && !room_id.starts_with('#') {
            return Err(format!(
                "{ENV_ROOM} একটি Matrix room id হতে হবে (যেমন !abc:matrix.org)"
            ));
        }
        Ok(Self {
            homeserver,
            access_token,
            room_id,
        })
    }

    pub fn from_env() -> Result<Self, String> {
        let homeserver =
            std::env::var(ENV_HOMESERVER).map_err(|_| format!("{ENV_HOMESERVER} সেট করা নেই"))?;
        let access_token =
            std::env::var(ENV_TOKEN).map_err(|_| format!("{ENV_TOKEN} সেট করা নেই"))?;
        let room_id = std::env::var(ENV_ROOM).map_err(|_| format!("{ENV_ROOM} সেট করা নেই"))?;
        Self::from_values(&homeserver, &access_token, &room_id)
    }
}

/// A message the homeserver accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessage {
    pub event_id: String,
}

/// Percent-encodes one path segment (Matrix room ids contain `!` and `:`).
pub fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub struct MatrixClient {
    config: MatrixConfig,
    timeout: Duration,
}

impl MatrixClient {
    pub fn new(config: MatrixConfig) -> Self {
        Self {
            config,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn config(&self) -> &MatrixConfig {
        &self.config
    }

    /// Send to the room this client was configured for.
    pub fn send_text(&self, body: &str) -> Result<SentMessage, String> {
        self.send_text_to(&self.config.room_id, body)
    }

    /// Send to an explicit room. The host binding is what decides whether the
    /// requested room is allowed; this function just performs the request.
    pub fn send_text_to(&self, room_id: &str, body: &str) -> Result<SentMessage, String> {
        let body = body.trim();
        if body.is_empty() {
            return Err("খালি বার্তা পাঠানো হবে না".to_string());
        }
        let room_id = room_id.trim();
        if room_id.is_empty() {
            return Err(format!("{ENV_ROOM} সেট করা নেই"));
        }

        let txn_id = next_txn_id();
        let url = format!(
            "{}/_matrix/client/v3/rooms/{}/send/m.room.message/{}",
            self.config.homeserver,
            encode_path_segment(room_id),
            txn_id
        );
        let payload = serde_json::json!({
            "msgtype": "m.text",
            "body": body,
        })
        .to_string();

        let agent = ureq::AgentBuilder::new().timeout(self.timeout).build();
        let response = agent
            .put(&url)
            .set(
                "Authorization",
                &format!("Bearer {}", self.config.access_token),
            )
            .set("Content-Type", "application/json")
            .send_string(&payload);

        match response {
            Ok(resp) => {
                let text = resp.into_string().unwrap_or_default();
                let parsed: serde_json::Value = serde_json::from_str(&text)
                    .map_err(|e| format!("Matrix উত্তর JSON নয়: {e}"))?;
                let event_id = parsed
                    .get("event_id")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string();
                if event_id.is_empty() {
                    return Err(format!("Matrix উত্তরে event_id নেই: {text}"));
                }
                Ok(SentMessage { event_id })
            }
            Err(ureq::Error::Status(code, resp)) => {
                let mut body = resp.into_string().unwrap_or_default();
                body.truncate(MAX_ERROR_BODY);
                Err(describe_status(code, &body))
            }
            Err(ureq::Error::Transport(transport)) => {
                Err(format!("Matrix নেটওয়ার্ক ত্রুটি: {transport}"))
            }
        }
    }
}

fn describe_status(code: u16, body: &str) -> String {
    let hint = match code {
        400 => "Matrix অনুরোধ প্রত্যাখ্যান করেছে",
        401 => "access token প্রত্যাখ্যাত",
        403 => "এই রুমে পোস্ট করার অনুমতি নেই",
        404 => "রুম পাওয়া যায়নি (room id যাচাই করুন)",
        429 => "রেট লিমিট — কিছুক্ষণ পরে চেষ্টা করুন",
        _ => "Matrix HTTP ত্রুটি",
    };
    let body = body.trim();
    if body.is_empty() {
        format!("{hint} (HTTP {code})")
    } else {
        format!("{hint} (HTTP {code}): {body}")
    }
}

fn next_txn_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("onuron-{millis}-{n}")
}

/// A signed-in Matrix session, persisted so the user does not have to paste a
/// token after every start.
///
/// The access token is a bearer credential: it is written to the session file
/// with owner-only permissions on Unix (`0600`). It is not encrypted, exactly
/// like a browser's cookie store.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub homeserver: String,
    pub access_token: String,
    pub user_id: String,
    #[serde(default)]
    pub device_id: String,
    /// Last room the user sent to (or `nilsend use` selected).
    #[serde(default)]
    pub room_id: String,
}

impl Session {
    /// Build a session from the JSON body of `POST /login`.
    pub fn from_login_response(homeserver: &str, body: &serde_json::Value) -> Result<Self, String> {
        let access_token = body
            .get("access_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let user_id = body
            .get("user_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if access_token.is_empty() || user_id.is_empty() {
            return Err("Matrix লগইন উত্তর অসম্পূর্ণ (access_token/user_id নেই)".to_string());
        }
        Ok(Self {
            homeserver: normalize_homeserver(homeserver)?,
            access_token,
            user_id,
            device_id: body
                .get("device_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            room_id: String::new(),
        })
    }

    pub fn to_config(&self) -> Result<MatrixConfig, String> {
        MatrixConfig::from_values(&self.homeserver, &self.access_token, &self.room_id)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let data = std::fs::read(path).map_err(|_| {
            "কোনো Matrix সেশন নেই — আগে `nilsend login <user>` চালান".to_string()
        })?;
        serde_json::from_slice(&data).map_err(|e| format!("সেশন ফাইল পড়া যায়নি: {e}"))
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("সেশন ফোল্ডার তৈরি করা যায়নি: {e}"))?;
        }
        let data = serde_json::to_vec_pretty(self).map_err(|e| format!("সেশন লিখতে ব্যর্থ: {e}"))?;
        std::fs::write(path, &data).map_err(|e| format!("সেশন সংরক্ষণ ব্যর্থ: {e}"))?;
        restrict_permissions(path)?;
        Ok(())
    }

    pub fn clear(path: &Path) -> Result<(), String> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("সেশন মুছে ফেলা যায়নি: {e}")),
        }
    }
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("সেশন ফাইলের অনুমতি সেট করা যায়নি: {e}"))
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> Result<(), String> {
    // Windows ACLs are inherited from the user profile; nothing to narrow here.
    Ok(())
}

fn normalize_homeserver(raw: &str) -> Result<String, String> {
    let homeserver = raw.trim().trim_end_matches('/').to_string();
    if homeserver.is_empty() {
        return Err(format!("{ENV_HOMESERVER} সেট করা নেই"));
    }
    if !(homeserver.starts_with("http://") || homeserver.starts_with("https://")) {
        return Err(format!(
            "{ENV_HOMESERVER} অবশ্যই http:// বা https:// দিয়ে শুরু হতে হবে"
        ));
    }
    Ok(homeserver)
}

fn request_json(
    venue: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&str>,
    timeout: Duration,
) -> Result<serde_json::Value, String> {
    let agent = ureq::AgentBuilder::new().timeout(timeout).build();
    let mut request = agent
        .request("POST", url)
        .set("Content-Type", "application/json");
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let response = match body {
        Some(body) => request.send_string(body),
        None => request.call(),
    };
    match response {
        Ok(resp) => {
            let text = resp.into_string().unwrap_or_default();
            serde_json::from_str(&text)
                .map_err(|e| format!("{venue} উত্তর JSON নয়: {e}"))
        }
        Err(ureq::Error::Status(code, resp)) => {
            let mut text = resp.into_string().unwrap_or_default();
            text.truncate(MAX_ERROR_BODY);
            Err(describe_status(code, text.trim()))
        }
        Err(ureq::Error::Transport(transport)) => {
            Err(format!("{venue} নেটওয়ার্ক ত্রুটি: {transport}"))
        }
    }
}

/// `POST /_matrix/client/v3/login` with a password.
pub fn login_password(homeserver: &str, user: &str, password: &str) -> Result<Session, String> {
    login_password_with_timeout(homeserver, user, password, DEFAULT_TIMEOUT)
}

pub fn login_password_with_timeout(
    homeserver: &str,
    user: &str,
    password: &str,
    timeout: Duration,
) -> Result<Session, String> {
    let homeserver = normalize_homeserver(homeserver)?;
    let user = user.trim();
    if user.is_empty() || password.is_empty() {
        return Err("লগইনের জন্য ইউজারনেম ও পাসওয়ার্ড দুটোই দরকার".to_string());
    }
    let body = serde_json::json!({
        "type": "m.login.password",
        "identifier": { "type": "m.id.user", "user": user },
        "password": password,
        "initial_device_display_name": "OnuronOS NilSend",
    })
    .to_string();

    let value = request_json(
        "Matrix লগইন",
        &format!("{homeserver}/_matrix/client/v3/login"),
        None,
        Some(&body),
        timeout,
    )
    .map_err(|e| {
        if e.contains("HTTP 401") || e.contains("HTTP 403") {
            format!("লগইন ব্যর্থ: ইউজারনেম বা পাসওয়ার্ড ভুল ({e})")
        } else {
            e
        }
    })?;
    Session::from_login_response(&homeserver, &value)
}

/// `GET /_matrix/client/v3/joined_rooms`.
pub fn joined_rooms(homeserver: &str, access_token: &str) -> Result<Vec<String>, String> {
    joined_rooms_with_timeout(homeserver, access_token, DEFAULT_TIMEOUT)
}

pub fn joined_rooms_with_timeout(
    homeserver: &str,
    access_token: &str,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    let homeserver = normalize_homeserver(homeserver)?;
    if access_token.trim().is_empty() {
        return Err(format!("{ENV_TOKEN} সেট করা নেই"));
    }
    let agent = ureq::AgentBuilder::new().timeout(timeout).build();
    let response = agent
        .get(&format!("{homeserver}/_matrix/client/v3/joined_rooms"))
        .set("Authorization", &format!("Bearer {access_token}"))
        .call();
    let value: serde_json::Value = match response {
        Ok(resp) => {
            let text = resp.into_string().unwrap_or_default();
            serde_json::from_str(&text)
                .map_err(|e| format!("Matrix rooms উত্তর JSON নয়: {e}"))?
        }
        Err(ureq::Error::Status(code, resp)) => {
            let mut text = resp.into_string().unwrap_or_default();
            text.truncate(MAX_ERROR_BODY);
            return Err(describe_status(code, text.trim()));
        }
        Err(ureq::Error::Transport(transport)) => {
            return Err(format!("Matrix নেটওয়ার্ক ত্রুটি: {transport}"));
        }
    };
    let rooms = value
        .get("joined_rooms")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    Ok(rooms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    struct RequestSeen {
        request_line: String,
        headers: String,
        body: String,
    }

    /// Serves exactly one HTTP request and replies with `status`/`reply_body`.
    /// This is a real socket, so the test exercises the actual HTTP path.
    fn spawn_server(
        status: &'static str,
        reply_body: &'static str,
    ) -> (u16, thread::JoinHandle<RequestSeen>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let split = loop {
                let n = sock.read(&mut buf).expect("read");
                if n == 0 {
                    panic!("client closed before sending headers");
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(split) = find_header_end(&raw) {
                    let head = String::from_utf8_lossy(&raw[..split]).to_string();
                    let content_length = content_length_of(&head);
                    while raw.len() < split + 4 + content_length {
                        let n = sock.read(&mut buf).expect("read body");
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                    }
                    break split;
                }
            };

            let head = String::from_utf8_lossy(&raw[..split]).to_string();
            let mut lines = head.lines();
            let request_line = lines.next().unwrap_or("").to_string();
            let headers = lines.collect::<Vec<_>>().join("\r\n");
            let body = String::from_utf8_lossy(&raw[split + 4..]).to_string();

            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply_body}",
                reply_body.len()
            );
            let _ = sock.write_all(response.as_bytes());
            RequestSeen {
                request_line,
                headers,
                body,
            }
        });
        (port, handle)
    }

    fn content_length_of(head: &str) -> usize {
        head.lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0)
    }

    fn find_header_end(raw: &[u8]) -> Option<usize> {
        raw.windows(4).position(|w| w == b"\r\n\r\n")
    }

    fn client_for(port: u16) -> MatrixClient {
        let config = MatrixConfig::from_values(
            &format!("http://127.0.0.1:{port}"),
            "syt_test_token",
            "!room:example.org",
        )
        .expect("config");
        MatrixClient::new(config)
    }

    #[test]
    fn encodes_a_matrix_room_id_as_one_path_segment() {
        assert_eq!(encode_path_segment("!abc:matrix.org"), "%21abc%3Amatrix.org");
        assert_eq!(encode_path_segment("plain-id_1.2~3"), "plain-id_1.2~3");
    }

    #[test]
    fn missing_settings_are_named() {
        let err = MatrixConfig::from_values("", "token", "!r:example.org").unwrap_err();
        assert!(err.contains(ENV_HOMESERVER), "{err}");
        let err =
            MatrixConfig::from_values("https://m.example", "", "!r:example.org").unwrap_err();
        assert!(err.contains(ENV_TOKEN), "{err}");
        let err = MatrixConfig::from_values("https://m.example", "t", "not-a-room").unwrap_err();
        assert!(err.contains(ENV_ROOM), "{err}");
        let err = MatrixConfig::from_values("m.example", "t", "!r:example.org").unwrap_err();
        assert!(err.contains("http://"), "{err}");
    }

    #[test]
    fn empty_message_is_refused_before_any_request() {
        let config =
            MatrixConfig::from_values("https://m.example", "token", "!r:example.org").unwrap();
        let err = MatrixClient::new(config).send_text("   ").unwrap_err();
        assert!(err.contains("খালি"), "{err}");
    }

    #[test]
    fn sends_an_m_text_message_through_the_client_server_api() {
        let (port, handle) = spawn_server("200 OK", r#"{"event_id":"$abc123"}"#);
        let sent = client_for(port)
            .send_text("নমস্কার Onuron")
            .expect("send must succeed");

        assert_eq!(sent.event_id, "$abc123");
        let seen = handle.join().expect("server thread");
        assert!(
            seen.request_line.starts_with(
                "PUT /_matrix/client/v3/rooms/%21room%3Aexample.org/send/m.room.message/onuron-"
            ),
            "{}",
            seen.request_line
        );
        assert!(
            seen.headers
                .to_lowercase()
                .contains("authorization: bearer syt_test_token"),
            "{}",
            seen.headers
        );
        let body: serde_json::Value = serde_json::from_str(&seen.body).expect("json body");
        assert_eq!(body["msgtype"], "m.text");
        assert_eq!(body["body"], "নমস্কার Onuron");
    }

    #[test]
    fn a_rejected_send_is_reported_with_the_server_reason() {
        let (port, handle) = spawn_server(
            "403 Forbidden",
            r#"{"errcode":"M_FORBIDDEN","error":"not in room"}"#,
        );
        let err = client_for(port)
            .send_text("hi")
            .expect_err("403 must be an error");
        assert!(err.contains("403"), "{err}");
        assert!(err.contains("not in room"), "{err}");
        handle.join().expect("server thread");
    }

    #[test]
    fn logs_in_and_builds_a_session() {
        let (port, handle) = spawn_server(
            "200 OK",
            r#"{"access_token":"syt_abc","user_id":"@joy:example.org","device_id":"DEV1"}"#,
        );
        let session = login_password(&format!("http://127.0.0.1:{port}"), "joy", "secret")
            .expect("login");
        assert_eq!(session.access_token, "syt_abc");
        assert_eq!(session.user_id, "@joy:example.org");
        assert_eq!(session.device_id, "DEV1");
        assert_eq!(session.homeserver, format!("http://127.0.0.1:{port}"));

        let seen = handle.join().expect("server thread");
        assert!(
            seen.request_line
                .starts_with("POST /_matrix/client/v3/login "),
            "{}",
            seen.request_line
        );
        let payload: serde_json::Value = serde_json::from_str(&seen.body).expect("json");
        assert_eq!(payload["type"], "m.login.password");
        assert_eq!(payload["identifier"]["user"], "joy");
        assert_eq!(payload["password"], "secret");
    }

    #[test]
    fn a_wrong_password_is_explained_as_a_login_failure() {
        let (port, handle) = spawn_server(
            "401 Unauthorized",
            r#"{"errcode":"M_FORBIDDEN","error":"Invalid password"}"#,
        );
        let err = login_password(&format!("http://127.0.0.1:{port}"), "joy", "nope")
            .expect_err("401 must fail");
        assert!(err.contains("লগইন ব্যর্থ"), "{err}");
        assert!(err.contains("401"), "{err}");
        handle.join().expect("server thread");
    }

    #[test]
    fn joined_rooms_returns_the_room_ids() {
        let (port, handle) = spawn_server("200 OK", r#"{"joined_rooms":["!a:b","!c:d"]}"#);
        let rooms = joined_rooms(&format!("http://127.0.0.1:{port}"), "syt_token")
            .expect("rooms");
        assert_eq!(rooms, vec!["!a:b".to_string(), "!c:d".to_string()]);
        let seen = handle.join().expect("server thread");
        assert!(
            seen.request_line
                .starts_with("GET /_matrix/client/v3/joined_rooms "),
            "{}",
            seen.request_line
        );
        assert!(
            seen.headers
                .to_lowercase()
                .contains("authorization: bearer syt_token"),
            "{}",
            seen.headers
        );
    }

    #[test]
    fn session_roundtrips_on_disk_and_is_owner_only() {
        let dir = std::env::temp_dir().join(format!(
            "nilmsg-session-test-{}-{}",
            std::process::id(),
            next_txn_id()
        ));
        let path = dir.join("session.json");
        let session = Session {
            homeserver: "https://matrix.org".into(),
            access_token: "syt_secret".into(),
            user_id: "@joy:matrix.org".into(),
            device_id: "DEV1".into(),
            room_id: "!room:matrix.org".into(),
        };
        session.save(&path).expect("save");
        let loaded = Session::load(&path).expect("load");
        assert_eq!(loaded, session);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "session file must be owner-only");
        }
        Session::clear(&path).expect("clear");
        assert!(Session::load(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
