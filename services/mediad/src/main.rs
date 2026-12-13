// services/mediad/src/main.rs — Media Indexer & Scanner Daemon (mediad)
// Scans device storage (/data/media, /data/dcim, /sdcard), classifies audio, video,
// and images by MIME type, maintains the indexed catalog, and serves media queries.
// IPC: nilprotocol frames on /run/nilos/media.sock (message range 0x0F00).

use nilprotocol::{
    Frame, MediaCatalogStats, MediaItem, MediaQueryRequest, MediaQueryResult, MediaRescanRequest,
    MediaRescanResult, MediaType, MessageType,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const MEDIA_SOCK_PATH: &str = "/run/nilos/media.sock";
pub const MEDIA_INDEX_PATH: &str = "/data/media/index.json";

// Message codes are the `MessageType::Media*` discriminants in
// `nilprotocol` (0x0F01..=0x0F06); `handle_frame` matches on the enum
// so daemon and clients share one definition.

pub const DEFAULT_MEDIA_SCAN_DIRS: &[&str] = &[
    "/data/media",
    "/data/dcim",
    "/sdcard/Music",
    "/sdcard/Pictures",
    "/sdcard/Movies",
    "/sdcard/Download",
];

/// Detects MediaType and MIME string from file extension
pub fn classify_media_file(filename: &str) -> Option<(MediaType, &'static str)> {
    let lower = filename.to_lowercase();
    let ext = lower.rsplit('.').next()?;

    match ext {
        // Audio
        "mp3" => Some((MediaType::Audio, "audio/mpeg")),
        "wav" => Some((MediaType::Audio, "audio/wav")),
        "flac" => Some((MediaType::Audio, "audio/flac")),
        "aac" => Some((MediaType::Audio, "audio/aac")),
        "ogg" => Some((MediaType::Audio, "audio/ogg")),
        "m4a" => Some((MediaType::Audio, "audio/mp4")),

        // Video
        "mp4" => Some((MediaType::Video, "video/mp4")),
        "mkv" => Some((MediaType::Video, "video/x-matroska")),
        "webm" => Some((MediaType::Video, "video/webm")),
        "avi" => Some((MediaType::Video, "video/x-msvideo")),

        // Image
        "jpg" | "jpeg" => Some((MediaType::Image, "image/jpeg")),
        "png" => Some((MediaType::Image, "image/png")),
        "webp" => Some((MediaType::Image, "image/webp")),
        "gif" => Some((MediaType::Image, "image/gif")),

        _ => None,
    }
}

/// Recursively scans a directory for recognized media files
pub fn scan_directory_for_media(dir: &Path, out_items: &mut Vec<MediaItem>, next_id: &mut u64) {
    if !dir.exists() || !dir.is_dir() {
        return;
    }

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                scan_directory_for_media(&path, out_items, next_id);
            } else if path.is_file() {
                if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
                    if let Some((mtype, mime)) = classify_media_file(file_name) {
                        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                        let modified = entry
                            .metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0);

                        out_items.push(MediaItem {
                            id: *next_id,
                            path: path.to_string_lossy().to_string(),
                            file_name: file_name.to_string(),
                            media_type: mtype,
                            size_bytes: size,
                            mime_type: mime.to_string(),
                            modified_ts: modified,
                        });
                        *next_id += 1;
                    }
                }
            }
        }
    }
}

pub struct MediaServiceState {
    pub items: Vec<MediaItem>,
    pub next_id: u64,
}

pub struct MediaService {
    pub state: Arc<Mutex<MediaServiceState>>,
    pub index_path: PathBuf,
}

impl MediaService {
    pub fn new(index_path: PathBuf) -> Self {
        let mut svc = Self {
            state: Arc::new(Mutex::new(MediaServiceState {
                items: Vec::new(),
                next_id: 1,
            })),
            index_path,
        };
        svc.load_index();
        svc
    }

    pub fn load_index(&mut self) {
        if let Ok(content) = fs::read_to_string(&self.index_path) {
            if let Ok(items) = serde_json::from_str::<Vec<MediaItem>>(&content) {
                let mut st = self.state.lock().unwrap();
                let max_id = items.iter().map(|it| it.id).max().unwrap_or(0);
                st.next_id = max_id + 1;
                st.items = items;
            }
        }
    }

    pub fn save_index(&self) -> std::io::Result<()> {
        if let Some(parent) = self.index_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let st = self.state.lock().unwrap();
        let json = serde_json::to_string_pretty(&st.items)?;
        fs::write(&self.index_path, json)
    }

    pub fn rescan_paths(&self, paths: &[&str]) {
        let mut new_items = Vec::new();
        let mut next_id = {
            let st = self.state.lock().unwrap();
            st.next_id
        };

        for &p in paths {
            let path = Path::new(p);
            scan_directory_for_media(path, &mut new_items, &mut next_id);
        }

        let mut st = self.state.lock().unwrap();
        st.next_id = next_id;
        st.items = new_items;
        drop(st);

        let _ = self.save_index();
    }

    pub fn query(
        &self,
        search_text: Option<&str>,
        filter_type: Option<MediaType>,
    ) -> Vec<MediaItem> {
        let st = self.state.lock().unwrap();
        st.items
            .iter()
            .filter(|it| {
                if let Some(mtype) = filter_type {
                    if it.media_type != mtype {
                        return false;
                    }
                }
                if let Some(query) = search_text {
                    let q = query.to_lowercase();
                    if !it.file_name.to_lowercase().contains(&q) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect()
    }

    pub fn get_stats(&self) -> MediaCatalogStats {
        let st = self.state.lock().unwrap();
        let total_items = st.items.len();
        let total_audio = st
            .items
            .iter()
            .filter(|i| i.media_type == MediaType::Audio)
            .count();
        let total_video = st
            .items
            .iter()
            .filter(|i| i.media_type == MediaType::Video)
            .count();
        let total_image = st
            .items
            .iter()
            .filter(|i| i.media_type == MediaType::Image)
            .count();
        let total_bytes = st.items.iter().map(|i| i.size_bytes).sum();

        MediaCatalogStats {
            total_items,
            total_audio,
            total_video,
            total_image,
            total_bytes,
            is_simulated: false,
        }
    }

    /// Answer one framed IPC request. Pure enough to unit-test without a socket.
    pub fn handle_frame(&self, frame: &Frame) -> Frame {
        self.handle_frame_for(frame, false)
    }

    /// Broker-aware dispatch (ADR-0044 amendment 4): peers admitted by
    /// an app-grant file (`media.read`) may query and read stats, but
    /// rescanning stays privileged — it rewrites the shared catalog
    /// index other clients trust.
    pub fn handle_frame_for(&self, frame: &Frame, broker_peer: bool) -> Frame {
        if broker_peer && MessageType::from(frame.message_type) == MessageType::MediaRescan {
            return nilsd::ipc::error_frame(
                frame.request_id,
                "broker peers may not rescan the media catalog",
            );
        }
        match MessageType::from(frame.message_type) {
            MessageType::Ping => Frame::new(MessageType::Pong, frame.request_id, b"pong".to_vec()),
            MessageType::MediaQuery => match frame.parse_json::<MediaQueryRequest>() {
                Ok(req) => {
                    let items = self.query(req.search.as_deref(), req.media_type);
                    nilsd::ipc::json_frame(
                        u16::from(MessageType::MediaQueryResult),
                        frame.request_id,
                        &MediaQueryResult { items },
                    )
                }
                Err(e) => {
                    nilsd::ipc::error_frame(frame.request_id, format!("invalid query payload: {e}"))
                }
            },
            MessageType::MediaRescan => {
                let paths = frame
                    .parse_json::<MediaRescanRequest>()
                    .ok()
                    .and_then(|req| req.paths)
                    .unwrap_or_else(|| {
                        DEFAULT_MEDIA_SCAN_DIRS
                            .iter()
                            .map(|s| s.to_string())
                            .collect()
                    });
                let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
                self.rescan_paths(&refs);
                nilsd::ipc::json_frame(
                    u16::from(MessageType::MediaRescanResult),
                    frame.request_id,
                    &MediaRescanResult {
                        indexed: self.get_stats().total_items,
                    },
                )
            }
            MessageType::MediaStats | MessageType::ServiceStatusRequest => nilsd::ipc::json_frame(
                u16::from(MessageType::MediaStatsResult),
                frame.request_id,
                &self.get_stats(),
            ),
            _ => nilsd::ipc::error_frame(
                frame.request_id,
                format!("unknown mediad message type {:#06x}", frame.message_type),
            ),
        }
    }
}

fn main() {
    let _ = nilsd::notify_ready("mediad", None);
    println!("[mediad] Media Indexer & Scanner Daemon starting...");
    let index_path = PathBuf::from(MEDIA_INDEX_PATH);
    let service = Arc::new(MediaService::new(index_path));

    // Initial scan
    service.rescan_paths(DEFAULT_MEDIA_SCAN_DIRS);
    let stats = service.get_stats();
    println!(
        "[mediad] Indexed {} media items (Audio: {}, Video: {}, Images: {}, Total size: {} bytes)",
        stats.total_items,
        stats.total_audio,
        stats.total_video,
        stats.total_image,
        stats.total_bytes
    );

    #[cfg(unix)]
    {
        // Env override mirrors powerd/netd: integration tests start a real
        // mediad on a private socket. Only the address changes.
        let sock_path = std::env::var("ONURON_MEDIA_SOCKET")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| MEDIA_SOCK_PATH.to_string());
        let svc = Arc::clone(&service);
        std::thread::spawn(move || {
            nilsd::ipc::serve_for("mediad", &sock_path, move |frame, broker_peer| {
                svc.handle_frame_for(frame, broker_peer)
            })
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
    fn test_classify_media_file_types() {
        assert_eq!(
            classify_media_file("song.mp3"),
            Some((MediaType::Audio, "audio/mpeg"))
        );
        assert_eq!(
            classify_media_file("movie.mp4"),
            Some((MediaType::Video, "video/mp4"))
        );
        assert_eq!(
            classify_media_file("photo.PNG"),
            Some((MediaType::Image, "image/png"))
        );
        assert_eq!(classify_media_file("archive.zip"), None);
    }

    #[test]
    fn test_scan_and_query_flow() {
        let tmp = std::env::temp_dir().join(format!("test_mediad_{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp);

        // Create mock media files
        let music_dir = tmp.join("Music");
        let dcim_dir = tmp.join("DCIM");
        let _ = fs::create_dir_all(&music_dir);
        let _ = fs::create_dir_all(&dcim_dir);

        fs::write(music_dir.join("track01.mp3"), b"ID3 fake audio").unwrap();
        fs::write(music_dir.join("track02.flac"), b"fLaC fake audio").unwrap();
        fs::write(dcim_dir.join("IMG_001.jpg"), b"\xff\xd8\xff fake jpeg").unwrap();
        fs::write(dcim_dir.join("notes.txt"), b"Not media").unwrap();

        let index_file = tmp.join("index.json");
        let service = MediaService::new(index_file);

        let tmp_str = tmp.to_string_lossy().to_string();
        service.rescan_paths(&[&tmp_str]);

        let stats = service.get_stats();
        assert_eq!(stats.total_items, 3);
        assert_eq!(stats.total_audio, 2);
        assert_eq!(stats.total_image, 1);
        assert_eq!(stats.total_video, 0);

        // Query by search string
        let q_results = service.query(Some("track01"), None);
        assert_eq!(q_results.len(), 1);
        assert_eq!(q_results[0].file_name, "track01.mp3");

        // Query by type
        let img_results = service.query(None, Some(MediaType::Image));
        assert_eq!(img_results.len(), 1);
        assert_eq!(img_results[0].file_name, "IMG_001.jpg");

        let _ = fs::remove_dir_all(tmp);
    }
}

#[cfg(test)]
mod ipc_tests {
    use super::*;

    #[test]
    fn rescan_and_query_over_frames() {
        let tmp = std::env::temp_dir().join(format!("mediad_ipc_{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp);
        fs::write(tmp.join("song.mp3"), b"id3").unwrap();
        fs::write(tmp.join("notes.txt"), b"x").unwrap();

        let svc = MediaService::new(tmp.join("index.json"));
        let rescan = MediaRescanRequest {
            paths: Some(vec![tmp.to_string_lossy().to_string()]),
        };
        let resp =
            svc.handle_frame(&Frame::with_json(MessageType::MediaRescan, 1, &rescan).unwrap());
        assert_eq!(resp.message_type, u16::from(MessageType::MediaRescanResult));
        let result: MediaRescanResult = resp.parse_json().unwrap();
        assert_eq!(result.indexed, 1, "only the mp3 is media");

        let query = MediaQueryRequest {
            search: Some("song".to_string()),
            media_type: Some(MediaType::Audio),
        };
        let resp = svc.handle_frame(&Frame::with_json(MessageType::MediaQuery, 2, &query).unwrap());
        let result: MediaQueryResult = resp.parse_json().unwrap();
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].file_name, "song.mp3");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn broker_peer_queries_but_cannot_rescan() {
        let tmp = std::env::temp_dir().join(format!("mediad_broker_{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp);
        fs::write(tmp.join("song.mp3"), b"id3").unwrap();

        let svc = MediaService::new(tmp.join("index.json"));
        // Privileged rescan indexes the file (existing behavior).
        let rescan = MediaRescanRequest {
            paths: Some(vec![tmp.to_string_lossy().to_string()]),
        };
        let resp =
            svc.handle_frame(&Frame::with_json(MessageType::MediaRescan, 1, &rescan).unwrap());
        assert_eq!(resp.message_type, u16::from(MessageType::MediaRescanResult));

        // Broker peer: query goes through, rescan is refused and the
        // catalog is untouched (a second file stays unindexed).
        fs::write(tmp.join("late.flac"), b"fLaC").unwrap();
        let query = MediaQueryRequest {
            search: None,
            media_type: None,
        };
        let resp = svc.handle_frame_for(
            &Frame::with_json(MessageType::MediaQuery, 2, &query).unwrap(),
            true,
        );
        assert_eq!(resp.message_type, u16::from(MessageType::MediaQueryResult));
        let resp = svc.handle_frame_for(
            &Frame::with_json(MessageType::MediaRescan, 3, &rescan).unwrap(),
            true,
        );
        assert_eq!(resp.message_type, u16::from(MessageType::ErrorResponse));
        let resp = svc.handle_frame(&Frame::with_json(MessageType::MediaQuery, 4, &query).unwrap());
        let result: MediaQueryResult = resp.parse_json().unwrap();
        assert_eq!(
            result.items.len(),
            1,
            "broker rescan must not index new files"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
