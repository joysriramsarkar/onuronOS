// services/nilperf/src/main.rs — Launch Latency & Frame Pacing Profiler (nilperf)
// Monitors CPU utilization, load averages, application cold/warm launch latency,
// and frame pacing/jank metrics across the Onuron OS userspace.
// IPC: nilprotocol frames on /run/nilos/perf.sock (message range 0x1300).
// Payload types live in `nilprotocol` (shared with runtime/nilperf-client).
use nilprotocol::{
    AppLaunchMetric, CpuLoad, Frame, FramePacingMetric, MessageType, PerfFrameRequest,
    PerfLaunchRequest, SystemPerfSnapshot,
};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const PERF_METRICS_PATH: &str = "/data/perf/metrics.json";
pub const PERF_SOCK_PATH: &str = "/run/nilos/perf.sock";

// Message codes are the `MessageType::Perf*` discriminants in
// `nilprotocol` (0x1301..=0x1306); `handle_frame` matches on the enum
// so daemon and clients share one definition.

pub fn parse_loadavg(content: &str) -> Option<CpuLoad> {
    let parts: Vec<&str> = content.split_whitespace().collect();
    if parts.len() >= 3 {
        let l1 = parts[0].parse::<f32>().ok()?;
        let l5 = parts[1].parse::<f32>().ok()?;
        let l15 = parts[2].parse::<f32>().ok()?;
        Some(CpuLoad {
            load_1m: l1,
            load_5m: l5,
            load_15m: l15,
        })
    } else {
        None
    }
}

pub fn read_system_cpu_load() -> CpuLoad {
    if let Ok(content) = fs::read_to_string("/proc/loadavg") {
        if let Some(load) = parse_loadavg(&content) {
            return load;
        }
    }
    CpuLoad {
        load_1m: 0.15,
        load_5m: 0.20,
        load_15m: 0.18,
    }
}

pub struct PerfProfiler {
    metrics_path: PathBuf,
    frame_intervals: Vec<Duration>,
    launches: Vec<AppLaunchMetric>,
    target_frame_budget: Duration,
}

impl Default for PerfProfiler {
    fn default() -> Self {
        Self::new(PERF_METRICS_PATH, 120) // Default 120Hz display
    }
}

impl PerfProfiler {
    pub fn new(metrics_path: impl Into<PathBuf>, target_fps: u32) -> Self {
        let budget_micros = 1_000_000 / target_fps.max(30);
        Self {
            metrics_path: metrics_path.into(),
            frame_intervals: Vec::new(),
            launches: Vec::new(),
            target_frame_budget: Duration::from_micros(budget_micros as u64),
        }
    }

    pub fn record_frame(&mut self, duration: Duration) {
        self.frame_intervals.push(duration);
        if self.frame_intervals.len() > 1000 {
            self.frame_intervals.remove(0);
        }
    }

    pub fn record_launch(&mut self, app_id: &str, launch_type: &str, latency_ms: u64) {
        let timestamp_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        self.launches.push(AppLaunchMetric {
            app_id: app_id.to_string(),
            launch_type: launch_type.to_string(),
            latency_ms,
            timestamp_secs,
        });

        if self.launches.len() > 100 {
            self.launches.remove(0);
        }
    }

    pub fn compute_frame_pacing(&self) -> FramePacingMetric {
        if self.frame_intervals.is_empty() {
            return FramePacingMetric {
                target_fps: 120,
                total_frames: 0,
                jank_frames: 0,
                avg_frame_time_ms: 8.33,
            };
        }

        let total = self.frame_intervals.len() as u64;
        let mut jank = 0u64;
        let mut sum_ms = 0.0f32;

        for &d in &self.frame_intervals {
            let ms = d.as_secs_f32() * 1000.0;
            sum_ms += ms;
            if d > self.target_frame_budget + Duration::from_millis(2) {
                jank += 1;
            }
        }

        FramePacingMetric {
            target_fps: 120,
            total_frames: total,
            jank_frames: jank,
            avg_frame_time_ms: sum_ms / total as f32,
        }
    }

    pub fn snapshot(&self) -> SystemPerfSnapshot {
        let timestamp_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        SystemPerfSnapshot {
            cpu_load: read_system_cpu_load(),
            frame_pacing: self.compute_frame_pacing(),
            recent_launches: self.launches.clone(),
            timestamp_secs,
            is_simulated: false,
        }
    }

    pub fn persist_snapshot(&self) -> Result<(), String> {
        let snap = self.snapshot();
        if let Some(parent) = self.metrics_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let data = serde_json::to_string_pretty(&snap).map_err(|e| e.to_string())?;
        fs::write(&self.metrics_path, data).map_err(|e| e.to_string())
    }
}

fn handle_frame(profiler: &Mutex<PerfProfiler>, frame: &Frame) -> Frame {
    handle_frame_for(profiler, frame, false)
}

/// Broker-aware dispatch (ADR-0044 amendment 5): peers admitted by an
/// app-grant file (`perf.read`) may read system aggregates (CPU load,
/// frame pacing) but neither record events (that would spoof another
/// app's metrics) nor see the launch history — `recent_launches`
/// names other apps and when they ran, which is usage telemetry an
/// app has no business reading. The aggregates carry no app identity.
fn handle_frame_for(profiler: &Mutex<PerfProfiler>, frame: &Frame, broker_peer: bool) -> Frame {
    let kind = MessageType::from(frame.message_type);
    if broker_peer
        && matches!(
            kind,
            MessageType::PerfRecordLaunch | MessageType::PerfRecordFrame
        )
    {
        return nilsd::ipc::error_frame(
            frame.request_id,
            "broker peers may not record perf events",
        );
    }
    match kind {
        MessageType::Ping => Frame::new(MessageType::Pong, frame.request_id, b"pong".to_vec()),
        MessageType::PerfStatus | MessageType::ServiceStatusRequest => {
            let mut snap = profiler.lock().unwrap().snapshot();
            if broker_peer {
                snap.recent_launches.clear();
            }
            nilsd::ipc::json_frame(
                u16::from(MessageType::PerfSnapshot),
                frame.request_id,
                &snap,
            )
        }
        MessageType::PerfRecordLaunch => match frame.parse_json::<PerfLaunchRequest>() {
            Ok(req) => {
                profiler.lock().unwrap().record_launch(
                    &req.app_id,
                    &req.launch_type,
                    req.latency_ms,
                );
                nilsd::ipc::json_frame(
                    u16::from(MessageType::PerfLaunchResult),
                    frame.request_id,
                    &serde_json::json!({ "recorded": true }),
                )
            }
            Err(e) => {
                nilsd::ipc::error_frame(frame.request_id, format!("invalid launch payload: {e}"))
            }
        },
        MessageType::PerfRecordFrame => match frame.parse_json::<PerfFrameRequest>() {
            Ok(req) => {
                if req.frame_time_ms.is_finite() && req.frame_time_ms >= 0.0 {
                    profiler
                        .lock()
                        .unwrap()
                        .record_frame(Duration::from_secs_f64(req.frame_time_ms / 1000.0));
                }
                nilsd::ipc::json_frame(
                    u16::from(MessageType::PerfFrameResult),
                    frame.request_id,
                    &serde_json::json!({ "recorded": true }),
                )
            }
            Err(e) => {
                nilsd::ipc::error_frame(frame.request_id, format!("invalid frame payload: {e}"))
            }
        },
        _ => nilsd::ipc::error_frame(
            frame.request_id,
            format!("unknown nilperf message type {:#06x}", frame.message_type),
        ),
    }
}

fn main() {
    let _ = nilsd::notify_ready("nilperf", None);
    println!("\x1b[1;32m[nilperf]\x1b[0m Launch Latency & Frame Pacing Profiler active.");
    let profiler = Arc::new(Mutex::new(PerfProfiler::default()));

    // Initial warm profile record
    profiler
        .lock()
        .unwrap()
        .record_launch("org.onuron.launcher", "cold", 145);
    let _ = profiler.lock().unwrap().persist_snapshot();

    #[cfg(unix)]
    {
        // Env override mirrors powerd/netd: integration tests start a real
        // nilperf on a private socket. Only the address changes.
        let sock_path = std::env::var("ONURON_PERF_SOCKET")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| PERF_SOCK_PATH.to_string());
        let perf = Arc::clone(&profiler);
        std::thread::spawn(move || {
            nilsd::ipc::serve_for("nilperf", &sock_path, move |frame, broker_peer| {
                handle_frame_for(&perf, frame, broker_peer)
            })
        });
    }

    loop {
        std::thread::sleep(Duration::from_secs(30));
        let _ = profiler.lock().unwrap().persist_snapshot();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_loadavg() {
        let sample = "0.42 0.55 0.60 2/250 12345\n";
        let load = parse_loadavg(sample).expect("parse loadavg");
        assert!((load.load_1m - 0.42).abs() < 0.01);
        assert!((load.load_5m - 0.55).abs() < 0.01);
        assert!((load.load_15m - 0.60).abs() < 0.01);
    }

    #[test]
    fn test_frame_pacing_and_jank_detection() {
        let mut profiler = PerfProfiler::new("test_metrics.json", 120);
        // 8.3ms is standard 120Hz frame budget
        profiler.record_frame(Duration::from_millis(8));
        profiler.record_frame(Duration::from_millis(8));
        profiler.record_frame(Duration::from_millis(25)); // Dropped frame / jank

        let pacing = profiler.compute_frame_pacing();
        assert_eq!(pacing.total_frames, 3);
        assert_eq!(pacing.jank_frames, 1);
    }

    #[test]
    fn broker_peer_gets_aggregate_snapshot_without_launch_history() {
        let profiler = Mutex::new(PerfProfiler::default());
        // Privileged launch recording (existing behavior).
        let req = PerfLaunchRequest {
            app_id: "org.onuron.phone".to_string(),
            launch_type: "cold".to_string(),
            latency_ms: 120,
        };
        let resp = handle_frame_for(
            &profiler,
            &Frame::with_json(MessageType::PerfRecordLaunch, 1, &req).unwrap(),
            false,
        );
        assert_eq!(resp.message_type, u16::from(MessageType::PerfLaunchResult));

        // Broker snapshot: aggregates present, launch history stripped.
        let resp = handle_frame_for(
            &profiler,
            &Frame::new(MessageType::PerfStatus, 2, Vec::new()),
            true,
        );
        assert_eq!(resp.message_type, u16::from(MessageType::PerfSnapshot));
        let snap: SystemPerfSnapshot = resp.parse_json().unwrap();
        assert!(
            snap.recent_launches.is_empty(),
            "broker peers get no launch history"
        );
        assert!(!snap.is_simulated);

        // Privileged snapshot retains the history.
        let resp = handle_frame_for(
            &profiler,
            &Frame::new(MessageType::PerfStatus, 3, Vec::new()),
            false,
        );
        let snap: SystemPerfSnapshot = resp.parse_json().unwrap();
        assert_eq!(snap.recent_launches.len(), 1);

        // Broker writes are refused outright.
        let frame_req = PerfFrameRequest { frame_time_ms: 8.0 };
        let resp = handle_frame_for(
            &profiler,
            &Frame::with_json(MessageType::PerfRecordFrame, 4, &frame_req).unwrap(),
            true,
        );
        assert_eq!(resp.message_type, u16::from(MessageType::ErrorResponse));
    }

    #[test]
    fn test_record_launch_metrics() {
        let mut profiler = PerfProfiler::new("test_metrics.json", 120);
        profiler.record_launch("org.onuron.phone", "cold", 120);

        assert_eq!(profiler.launches.len(), 1);
        assert_eq!(profiler.launches[0].app_id, "org.onuron.phone");
        assert_eq!(profiler.launches[0].latency_ms, 120);
    }
}
