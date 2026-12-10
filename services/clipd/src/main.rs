// services/clipd/src/main.rs — System Clipboard Manager with Bounded Size & TTL Expiry
use std::thread;
use std::time::{Duration, Instant};

pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
pub const DEFAULT_TTL_SECS: u64 = 300;

#[derive(Debug, Clone)]
pub struct ClipboardStore {
    content: Option<(String, Instant)>,
    ttl: Duration,
}

impl Default for ClipboardStore {
    fn default() -> Self {
        Self::new(Duration::from_secs(DEFAULT_TTL_SECS))
    }
}

impl ClipboardStore {
    pub fn new(ttl: Duration) -> Self {
        Self { content: None, ttl }
    }

    pub fn set(&mut self, text: &str) -> Result<(), String> {
        if text.len() > MAX_CLIPBOARD_BYTES {
            return Err(format!(
                "clipboard payload exceeds maximum size ({} > {})",
                text.len(),
                MAX_CLIPBOARD_BYTES
            ));
        }
        self.content = Some((text.to_string(), Instant::now()));
        Ok(())
    }

    pub fn get(&mut self) -> Option<String> {
        if let Some((ref val, ts)) = self.content {
            if ts.elapsed() <= self.ttl {
                return Some(val.clone());
            }
        }
        self.content = None;
        None
    }

    pub fn clear(&mut self) {
        self.content = None;
    }

    pub fn handle_command(&mut self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed == "GET" {
            match self.get() {
                Some(v) => format!("VALUE {}\n", v),
                None => "EMPTY\n".to_string(),
            }
        } else if trimmed == "CLEAR" {
            self.clear();
            "OK\n".to_string()
        } else if let Some(rest) = trimmed.strip_prefix("SET ") {
            match self.set(rest) {
                Ok(()) => "OK\n".to_string(),
                Err(e) => format!("ERR {}\n", e),
            }
        } else {
            "ERR unknown command\n".to_string()
        }
    }
}

fn main() {
    println!("[clipd] System Clipboard Manager starting...");
    let sock_path = std::env::var("ONURON_CLIP_SOCKET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/run/nilos/clip.sock".to_string());
    let _ = nilsd::notify_ready("clipd", Some(&sock_path));
    let mut store = ClipboardStore::default();

    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        let policy = nilsd::auth::load_default_policy();
        if let Ok(listener) = nilsd::first_listener_or_bind(&sock_path) {
            println!("[clipd] Active on {sock_path}");
            for stream in listener.incoming() {
                if let Ok(s) = stream {
                    if !nilsd::auth::authorize_stream(&policy, "clipd", &s) {
                        continue;
                    }
                    // One line command per connection. Read one full
                    // line, bounded at MAX+64 bytes (the previous
                    // single 4096-byte read silently truncated larger
                    // SET payloads; read_to_string would block until
                    // the client half-closes, deadlocking the reply).
                    let mut reader = BufReader::new(s);
                    let mut line = String::new();
                    let cap = (MAX_CLIPBOARD_BYTES + 64) as u64;
                    {
                        use std::io::Read as _;
                        let mut limited = reader.by_ref().take(cap);
                        let _ = limited.read_line(&mut line);
                    }
                    let resp = store.handle_command(&line);
                    let _ = reader.into_inner().write_all(resp.as_bytes());
                }
            }
            return;
        }
    }

    let _ = &mut store;
    println!("[clipd] System Clipboard Manager active.");
    loop {
        thread::sleep(Duration::from_secs(60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clipboard_set_get_clear_and_size_limit() {
        let mut store = ClipboardStore::default();
        assert_eq!(store.handle_command("GET"), "EMPTY\n");
        assert_eq!(store.handle_command("SET OnuronText"), "OK\n");
        assert_eq!(store.handle_command("GET"), "VALUE OnuronText\n");
        assert_eq!(store.handle_command("CLEAR"), "OK\n");
        assert_eq!(store.handle_command("GET"), "EMPTY\n");

        let huge = "x".repeat(MAX_CLIPBOARD_BYTES + 10);
        assert!(store.set(&huge).is_err());
    }

    #[test]
    fn test_clipboard_ttl_expiry() {
        let mut store = ClipboardStore::new(Duration::from_millis(1));
        store.set("secret").unwrap();
        thread::sleep(Duration::from_millis(10));
        assert!(store.get().is_none());
    }
}
