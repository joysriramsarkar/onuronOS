// services/nilstore/src/main.rs — OnuronOS 4KiB Content-Addressed Delta Chunk Server & Cache Manager
// Manages the local disk cache at /data/chunks and serves chunk put/get/has
// over nilprotocol frames on /run/nilos/store.sock (message range 0x1100).
use nilprotocol::{Frame, MessageType};

const MSG_PING: u16 = 0x0001;
const MSG_STATUS_REQUEST: u16 = 0x0005;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_CHUNK_DIR: &str = "/data/chunks";
pub const STORE_SOCK_PATH: &str = "/run/nilos/store.sock";
pub const MAX_CHUNK_BYTES: usize = 64 * 1024;

pub const STORE_PUT: u16 = 0x1101;
pub const STORE_GET: u16 = 0x1102;
pub const STORE_HAS: u16 = 0x1103;
pub const STORE_STATS: u16 = 0x1104;
pub const STORE_PUT_RESULT: u16 = 0x1105;
pub const STORE_CHUNK: u16 = 0x1106;
pub const STORE_HAS_RESULT: u16 = 0x1107;
pub const STORE_STATS_RESULT: u16 = 0x1108;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StorePutRequest {
    pub data_hex: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StorePutResult {
    pub hash: String,
    pub size: usize,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StoreGetRequest {
    pub hash: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StoreChunk {
    pub found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_hex: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StoreStats {
    pub cached_chunks: usize,
}

#[derive(Debug, Clone)]
pub struct ChunkStore {
    base_dir: PathBuf,
}

impl Default for ChunkStore {
    fn default() -> Self {
        Self::new(DEFAULT_CHUNK_DIR)
    }
}

impl ChunkStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let base_dir = dir.into();
        let _ = fs::create_dir_all(&base_dir);
        Self { base_dir }
    }

    pub fn chunk_path(&self, hash: &str) -> PathBuf {
        if !Self::is_valid_chunk_hash(hash) {
            return self.base_dir.join(".invalid");
        }
        if hash.len() >= 2 {
            self.base_dir.join(&hash[..2]).join(hash)
        } else {
            self.base_dir.join(hash)
        }
    }

    pub fn has_chunk(&self, hash: &str) -> bool {
        self.chunk_path(hash).is_file()
    }

    pub fn get_chunk(&self, hash: &str) -> Option<Vec<u8>> {
        fs::read(self.chunk_path(hash)).ok()
    }

    pub fn store_chunk(&self, hash: &str, data: &[u8]) -> Result<(), String> {
        if !Self::is_valid_chunk_hash(hash) {
            return Err("invalid chunk hash".to_string());
        }
        let path = self.chunk_path(hash);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?
        }
        fs::write(path, data).map_err(|e| e.to_string())
    }

    pub fn count_cached_chunks(&self) -> usize {
        let mut count = 0;
        if let Ok(entries) = fs::read_dir(&self.base_dir) {
            for sub in entries.flatten() {
                if sub.path().is_dir() {
                    if let Ok(files) = fs::read_dir(sub.path()) {
                        count += files.flatten().count();
                    }
                }
            }
        }
        count
    }

    /// Content-addressed chunk hashes must be hex digests. Reject any
    /// component that could escape `base_dir` (path traversal): no `..`,
    /// no `/`, no `\`, and only ASCII hex characters.
    fn is_valid_chunk_hash(hash: &str) -> bool {
        !hash.is_empty()
            && !hash.contains("..")
            && !hash.contains('/')
            && !hash.contains('\\')
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
    }

    /// Answer one framed IPC request. Pure enough to unit-test without a socket.
    pub fn handle_frame(&self, frame: &Frame) -> Frame {
        match frame.message_type {
            MSG_PING => Frame::new(MessageType::Pong, frame.request_id, b"pong".to_vec()),
            STORE_PUT => match frame.parse_json::<StorePutRequest>() {
                Ok(req) => match decode_hex(&req.data_hex) {
                    Some(data) if data.len() <= MAX_CHUNK_BYTES => {
                        let hash = sha256_hex(&data);
                        match self.store_chunk(&hash, &data) {
                            Ok(()) => nilsd::ipc::json_frame(
                                STORE_PUT_RESULT,
                                frame.request_id,
                                &StorePutResult {
                                    hash,
                                    size: data.len(),
                                },
                            ),
                            Err(e) => nilsd::ipc::error_frame(frame.request_id, e),
                        }
                    }
                    Some(_) => nilsd::ipc::error_frame(
                        frame.request_id,
                        format!("chunk exceeds {MAX_CHUNK_BYTES} bytes"),
                    ),
                    None => nilsd::ipc::error_frame(frame.request_id, "data_hex is not hex"),
                },
                Err(e) => {
                    nilsd::ipc::error_frame(frame.request_id, format!("invalid put payload: {e}"))
                }
            },
            STORE_GET => match frame.parse_json::<StoreGetRequest>() {
                Ok(req) => {
                    let chunk = self.get_chunk(&req.hash).map(|data| StoreChunk {
                        found: true,
                        data_hex: Some(encode_hex(&data)),
                    });
                    nilsd::ipc::json_frame(
                        STORE_CHUNK,
                        frame.request_id,
                        &chunk.unwrap_or(StoreChunk {
                            found: false,
                            data_hex: None,
                        }),
                    )
                }
                Err(e) => {
                    nilsd::ipc::error_frame(frame.request_id, format!("invalid get payload: {e}"))
                }
            },
            STORE_HAS => match frame.parse_json::<StoreGetRequest>() {
                Ok(req) => {
                    let present = self.has_chunk(&req.hash);
                    nilsd::ipc::json_frame(
                        STORE_HAS_RESULT,
                        frame.request_id,
                        &serde_json::json!({ "present": present }),
                    )
                }
                Err(e) => {
                    nilsd::ipc::error_frame(frame.request_id, format!("invalid has payload: {e}"))
                }
            },
            STORE_STATS | MSG_STATUS_REQUEST => nilsd::ipc::json_frame(
                STORE_STATS_RESULT,
                frame.request_id,
                &StoreStats {
                    cached_chunks: self.count_cached_chunks(),
                },
            ),
            other => nilsd::ipc::error_frame(
                frame.request_id,
                format!("unknown nilstore message type {other:#06x}"),
            ),
        }
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    encode_hex(&digest)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn main() {
    let _ = nilsd::notify_ready("nilstore", None);
    let store = std::sync::Arc::new(ChunkStore::default());
    println!(
        "[nilstore] 4KiB Content-Addressed Delta Chunk Server active. Cached chunks: {}",
        store.count_cached_chunks()
    );

    #[cfg(unix)]
    {
        let svc = std::sync::Arc::clone(&store);
        std::thread::spawn(move || {
            nilsd::ipc::serve("nilstore", STORE_SOCK_PATH, move |frame| {
                svc.handle_frame(frame)
            })
        });
    }

    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_chunk_store_write_and_retrieve() {
        let tmp = std::env::temp_dir().join(format!("nilstore_test_{}", std::process::id()));
        let store = ChunkStore::new(&tmp);

        let fake_hash = "abcdef0123456789";
        let data = b"sample chunk data 4096";

        assert!(!store.has_chunk(fake_hash));
        assert!(store.store_chunk(fake_hash, data).is_ok());
        assert!(store.has_chunk(fake_hash));
        assert_eq!(store.get_chunk(fake_hash).unwrap(), data);

        let _ = fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod ipc_tests {
    use super::*;

    #[test]
    fn put_get_has_round_trip_over_frames() {
        let tmp = std::env::temp_dir().join(format!("nilstore_ipc_{}", std::process::id()));
        let store = ChunkStore::new(&tmp);

        let put = Frame::with_json(
            STORE_PUT,
            1,
            &StorePutRequest {
                data_hex: "6869".to_string(),
            },
        )
        .unwrap();
        let resp = store.handle_frame(&put);
        assert_eq!(resp.message_type, STORE_PUT_RESULT);
        let result: StorePutResult = resp.parse_json().unwrap();
        assert_eq!(result.size, 2);

        let get = Frame::with_json(
            STORE_GET,
            2,
            &StoreGetRequest {
                hash: result.hash.clone(),
            },
        )
        .unwrap();
        let chunk: StoreChunk = store.handle_frame(&get).parse_json().unwrap();
        assert!(chunk.found);
        assert_eq!(chunk.data_hex.as_deref(), Some("6869"));

        let has = Frame::with_json(STORE_HAS, 3, &StoreGetRequest { hash: result.hash }).unwrap();
        let present: serde_json::Value = store.handle_frame(&has).parse_json().unwrap();
        assert_eq!(present["present"], true);

        let _ = fs::remove_dir_all(&tmp);
    }
}
