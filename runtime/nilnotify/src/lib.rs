// runtime/nilnotify/src/lib.rs — Onuron OS Notification Client & Persistent Store
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const NOTIFICATIONS_FILE: &str = "/data/notifications/notifications.json";
pub const MAX_NOTIFICATIONS: usize = 64;

/// Socket notifyd listens on (PID 1 binds the activation listener there).
pub const NOTIFY_SOCKET_PATH: &str = "/run/nilos/notify.sock";

/// Environment override for the notify socket path (integration tests that
/// start a real notifyd on a private socket). Only the address changes.
pub const NOTIFY_SOCKET_ENV: &str = "ONURON_NOTIFY_SOCKET";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationItem {
    pub id: u64,
    pub app: String,
    pub title: String,
    pub body: String,
    pub timestamp: u64,
    pub read: bool,
}

pub struct Client;

impl Client {
    pub fn is_ready() -> bool {
        true
    }
}

pub struct NotificationClient;

impl NotificationClient {
    pub fn default_store_path() -> PathBuf {
        let p = Path::new(NOTIFICATIONS_FILE);
        if p.parent().map(|d| d.exists()).unwrap_or(false) || Path::new("/data").exists() {
            p.to_path_buf()
        } else {
            std::env::temp_dir().join("onuron_notifications.json")
        }
    }

    pub fn load_from(path: &Path) -> Vec<NotificationItem> {
        if !path.exists() {
            return Vec::new();
        }
        match fs::read_to_string(path) {
            Ok(text) => serde_json::from_str::<Vec<NotificationItem>>(&text).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    pub fn save_atomic(path: &Path, items: &[NotificationItem]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("tmp");
        let bytes = serde_json::to_vec_pretty(items).map_err(|e| e.to_string())?;
        {
            let mut file = File::create(&tmp).map_err(|e| e.to_string())?;
            file.write_all(&bytes).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
        }
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    pub fn post_to(
        path: &Path,
        app: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<NotificationItem, String> {
        let mut items = Self::load_from(path);
        let next_id = items.iter().map(|n| n.id).max().unwrap_or(0) + 1;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let item = NotificationItem {
            id: next_id,
            app: app.into(),
            title: title.into(),
            body: body.into(),
            timestamp: now,
            read: false,
        };
        items.insert(0, item.clone());
        if items.len() > MAX_NOTIFICATIONS {
            items.truncate(MAX_NOTIFICATIONS);
        }
        Self::save_atomic(path, &items)?;
        Ok(item)
    }

    pub fn dismiss_from(path: &Path, id: u64) -> Result<bool, String> {
        let mut items = Self::load_from(path);
        let prev_len = items.len();
        items.retain(|n| n.id != id);
        if items.len() < prev_len {
            Self::save_atomic(path, &items)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn clear_all(path: &Path) -> Result<(), String> {
        Self::save_atomic(path, &[])
    }

    pub fn post(
        app: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<NotificationItem, String> {
        Self::post_reporting(app, title, body).1
    }

    /// The socket this client talks to: env override, else the device path.
    pub fn socket_path() -> String {
        match std::env::var(NOTIFY_SOCKET_ENV) {
            Ok(v) if !v.is_empty() => v,
            _ => NOTIFY_SOCKET_PATH.to_string(),
        }
    }

    /// Post a notification over IPC only, and fail unless notifyd accepts
    /// it. Unlike [`Self::post`], this never writes the local store
    /// directly: the daemon is the only writer, so a broker denial (an app
    /// without the `notify.post` grant, ADR-0044 amendment) is an `Err`
    /// here instead of a locally-forged notification. The daemon decides
    /// the attributed `app` for broker peers — the value passed here is
    /// what a privileged client claims; an app claiming to be another app
    /// is overridden daemon-side from its grant file.
    pub fn try_post(
        app: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<(), String> {
        Self::try_post_at(&Self::socket_path(), app, title, body)
    }

    /// [`Self::try_post`] against an explicit socket path (tests).
    pub fn try_post_at(
        socket: &str,
        app: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<(), String> {
        let app = app.into();
        let title = title.into();
        let body = body.into();
        // The legacy line protocol is `app|title|body`; a delimiter or
        // newline in a field would let a client forge extra fields.
        for field in [&app, &title, &body] {
            if field.contains('|') || field.contains('\n') {
                return Err("notification fields must not contain '|' or newline".into());
            }
        }
        #[cfg(unix)]
        {
            use std::io::{Read, Write};
            use std::os::unix::net::UnixStream;

            let mut stream = UnixStream::connect(socket)
                .map_err(|e| format!("notifyd is not reachable on {socket}: {e}"))?;
            let wire = format!("{app}|{title}|{body}\n");
            stream
                .write_all(wire.as_bytes())
                .map_err(|e| format!("notifyd write failed: {e}"))?;
            let mut reply = String::new();
            stream
                .read_to_string(&mut reply)
                .map_err(|e| format!("notifyd reply read failed: {e}"))?;
            return match reply.trim() {
                "OK" => Ok(()),
                other => Err(format!("notifyd refused the notification: {other:?}")),
            };
        }
        #[cfg(not(unix))]
        {
            let _ = socket;
            Err("notifyd socket is unavailable on this platform".into())
        }
    }

    /// Like `post`, but also says whether `notifyd` actually received the line.
    ///
    /// The daemon and the local store are two paths: `post` writes the store
    /// even when the socket is absent or denied, so its `Ok` cannot prove the
    /// IPC path works. A caller that must know (a boot check, a test) uses the
    /// flag; a UI keeps using `post`.
    pub fn post_reporting(
        app: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> (bool, Result<NotificationItem, String>) {
        let app_s = app.into();
        let title_s = title.into();
        let body_s = body.into();

        let mut delivered = false;
        #[cfg(unix)]
        {
            use std::os::unix::net::UnixStream;
            if let Ok(mut stream) = UnixStream::connect(Self::socket_path()) {
                let wire = format!("{}|{}|{}\n", app_s, title_s, body_s);
                delivered = stream.write_all(wire.as_bytes()).is_ok();
            }
        }

        (
            delivered,
            Self::post_to(&Self::default_store_path(), app_s, title_s, body_s),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_post_list_dismiss_and_clear_notifications() {
        let dir = std::env::temp_dir().join("onuron_nilnotify_test");
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("notifications.json");

        assert!(NotificationClient::load_from(&file).is_empty());

        let n1 = NotificationClient::post_to(
            &file,
            "nilpkg",
            "Package Installed",
            "org.onuron.hello v1.0.0",
        )
        .unwrap();
        let n2 = NotificationClient::post_to(&file, "powerd", "Battery Notice", "Battery at 85%")
            .unwrap();
        assert_eq!(n1.id, 1);
        assert_eq!(n2.id, 2);

        let list = NotificationClient::load_from(&file);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].title, "Battery Notice");

        assert!(NotificationClient::dismiss_from(&file, 1).unwrap());
        assert_eq!(NotificationClient::load_from(&file).len(), 1);

        NotificationClient::clear_all(&file).unwrap();
        assert!(NotificationClient::load_from(&file).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn try_post_requires_the_daemons_ok_reply() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!(
            "nilnotify-ipc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("notify.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        // Fake notifyd: accept once, reply OK.
        let server_sock = sock.clone();
        let server = std::thread::spawn(move || {
            let _ = server_sock;
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 256];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"OK\n");
            }
        });
        let r = NotificationClient::try_post_at(
            sock.to_str().unwrap(),
            "org.onuron.appcheck",
            "Title",
            "Body",
        );
        assert_eq!(r, Ok(()));
        let _ = server.join();

        // Missing daemon: Err, never a locally forged success.
        let missing = dir.join("absent.sock");
        assert!(NotificationClient::try_post_at(missing.to_str().unwrap(), "a", "t", "b").is_err());
        // Delimiter injection is refused before anything is sent.
        assert!(
            NotificationClient::try_post_at(sock.to_str().unwrap(), "a|evil", "t", "b").is_err()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
