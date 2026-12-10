// services/notifyd/src/main.rs — Notification Broker
//
// IPC on /run/nilos/notify.sock. Two clients exist:
//   * the canonical framed protocol (`nilprotocol`: Ping/status), used by probes
//     and by anything that expects the same wire format as every other service;
//   * the legacy `app|title|body\n` line the notification client still writes.
// The first four bytes decide which one a connection speaks.
use nilnotify::{NotificationClient, NotificationItem};
use nilprotocol::{Frame, MessageType};
#[cfg(unix)]
use std::io::{Read, Write};
use std::path::Path;

/// Parse one legacy `app|title|body` line and store it.
///
/// `attributed_app` is set for broker-granted app peers (ADR-0044
/// amendment): the daemon then *overrides* whatever app the client
/// claims with the identity from the launcher-written grant file
/// (kernel-attested uid → `app_id`). An app therefore cannot post as
/// "system" or as another app. Privileged static-policy clients
/// (shell, root) pass `None` and keep their asserted identity.
pub fn process_notification_message(
    store_path: &Path,
    raw: &str,
    attributed_app: Option<&str>,
) -> Option<NotificationItem> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.splitn(3, '|').collect();
    let (claimed, title, body) = match parts.as_slice() {
        [a, t, b] => (a.trim(), t.trim(), b.trim()),
        [t, b] => ("system", t.trim(), b.trim()),
        [b] => ("system", "System Notification", b.trim()),
        _ => return None,
    };
    let app = attributed_app.unwrap_or(claimed);
    NotificationClient::post_to(store_path, app, title, body).ok()
}

/// Answer the canonical framed protocol. Posting a notification stays on the
/// legacy line protocol; a framed request is a liveness/status check, and an
/// unknown type is an explicit error rather than a closed socket.
fn handle_framed(frame: &Frame) -> Frame {
    match MessageType::from(frame.message_type) {
        MessageType::Ping => Frame::new(MessageType::Pong, frame.request_id, b"pong".to_vec()),
        MessageType::ServiceStatusRequest => {
            let status = nilprotocol::ServiceStatusPayload {
                service_name: "notifyd".to_string(),
                is_ready: true,
                is_simulated: false,
                backend_name: "notification store".to_string(),
                uptime_secs: 0,
                request_count: 0,
                last_error: None,
            };
            Frame::with_json(
                MessageType::ServiceStatusResponse,
                frame.request_id,
                &status,
            )
            .unwrap_or_else(|e| {
                Frame::new(
                    MessageType::ErrorResponse,
                    frame.request_id,
                    e.to_string().into_bytes(),
                )
            })
        }
        _ => Frame::new(
            MessageType::ErrorResponse,
            frame.request_id,
            b"unsupported message type".to_vec(),
        ),
    }
}

fn main() {
    println!("[notifyd] Notification Broker starting...");
    let _ = nilsd::notify_ready("notifyd", Some("/run/nilos/notify.sock"));
    #[cfg(unix)]
    {
        let policy = nilsd::auth::load_default_policy();
        let store_path = NotificationClient::default_store_path();
        if let Ok(listener) = nilsd::first_listener_or_bind("/run/nilos/notify.sock") {
            println!("[notifyd] Notification Broker active on /run/nilos/notify.sock");
            for stream in listener.incoming() {
                if let Ok(mut s) = stream {
                    // C1: only explicitly authorized peers may post banners.
                    // Broker-granted app peers (ADR-0044 amendment) post
                    // under their grant-file identity, never a claimed one.
                    let Some(basis) =
                        nilsd::auth::authorize_stream_with_basis(&policy, "notifyd", &s)
                    else {
                        continue;
                    };
                    let attributed_app: Option<String> =
                        if basis == nilsd::auth::AuthorizationBasis::AppGrant {
                            match nilsd::auth::peer_cred(&s) {
                                Ok(cred) => Some(
                                    policy
                                        .app_grant_app_id("notifyd", cred)
                                        .unwrap_or_else(|| format!("uid:{}", cred.uid)),
                                ),
                                Err(e) => {
                                    eprintln!(
                                    "[notifyd] cannot read peer credentials for attribution: {e}"
                                );
                                    continue;
                                }
                            }
                        } else {
                            None
                        };
                    let mut head = [0u8; 4];
                    let Ok(n) = s.read(&mut head) else {
                        continue;
                    };
                    if n == 0 {
                        continue;
                    }
                    if n == 4 && head == nilprotocol::PROTOCOL_MAGIC {
                        let mut wire = std::io::Cursor::new(head.to_vec()).chain(&mut s);
                        match Frame::read_from(&mut wire) {
                            Ok(frame) => {
                                let response = handle_framed(&frame);
                                let _ = nilprotocol::write_frame(&mut s, &response);
                            }
                            Err(e) => eprintln!("[notifyd] malformed frame: {e}"),
                        }
                        continue;
                    }
                    // Legacy line protocol (the client writes `app|title|body`).
                    let mut buf = vec![0u8; 1024];
                    let used = head[..n].to_vec();
                    let extra = s.read(&mut buf).unwrap_or(0);
                    let mut msg = used;
                    msg.extend_from_slice(&buf[..extra]);
                    let msg = String::from_utf8_lossy(&msg);
                    if let Some(item) =
                        process_notification_message(&store_path, &msg, attributed_app.as_deref())
                    {
                        println!(
                            "[NOTIFY BANNER] [{}] {}: {}",
                            item.app, item.title, item.body
                        );
                        let _ = s.write_all(b"OK\n");
                    } else {
                        let _ = s.write_all(b"ERR empty\n");
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        println!(
            "[notifyd] Notification store ready at {}.",
            NotificationClient::default_store_path().display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framed_ping_returns_pong() {
        let ping = Frame::new(MessageType::Ping, 3, Vec::new());
        let pong = handle_framed(&ping);
        assert_eq!(MessageType::from(pong.message_type), MessageType::Pong);
        assert_eq!(pong.request_id, 3);
    }

    #[test]
    fn framed_unknown_type_is_an_error_not_a_silent_close() {
        let frame = Frame::new(MessageType::from(0x0DFF), 1, Vec::new());
        let reply = handle_framed(&frame);
        assert_eq!(
            MessageType::from(reply.message_type),
            MessageType::ErrorResponse
        );
    }

    #[test]
    fn test_process_notification_message_formats() {
        let dir = std::env::temp_dir().join("onuron_notifyd_test");
        let _ = std::fs::remove_dir_all(&dir);
        let store = dir.join("notifications.json");

        let item1 =
            process_notification_message(&store, "nilupd|System Update|Slot B staged", None)
                .unwrap();
        assert_eq!(item1.app, "nilupd");
        assert_eq!(item1.title, "System Update");
        assert_eq!(item1.body, "Slot B staged");

        let item2 = process_notification_message(&store, "Quick Alert", None).unwrap();
        assert_eq!(item2.app, "system");
        assert_eq!(item2.body, "Quick Alert");

        assert!(process_notification_message(&store, "   ", None).is_none());

        // Broker attribution (ADR-0044 amendment): a granted app claiming
        // to be "system" is stored under its grant-file identity instead.
        let item3 = process_notification_message(
            &store,
            "system|Fake system notice|Body",
            Some("org.onuron.appcheck"),
        )
        .unwrap();
        assert_eq!(item3.app, "org.onuron.appcheck");
        assert_eq!(item3.title, "Fake system notice");

        let all = NotificationClient::load_from(&store);
        assert_eq!(all.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
