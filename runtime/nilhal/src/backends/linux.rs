// runtime/nilhal/src/backends/linux.rs — Native Linux Hardware Backend (sysfs, evdev, DRM)
use crate::traits::*;
use crate::value::{CapabilityMatrix, HalValue, Provenance};
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
#[path = "evdev.rs"]
mod evdev;

/// Largest plausible panel dimension; anything bigger is malformed sysfs.
const MAX_PANEL_DIMENSION: u32 = 16_384;

/// Panel geometry detected from sysfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedPanel {
    pub width: u32,
    pub height: u32,
    /// The sysfs file that supplied the numbers, for diagnostics.
    pub source: String,
}

/// Linux display: a sysfs panel probe plus the backlight node.
///
/// Frame presentation is **not** here. `runtime/nilui-gpu`'s
/// `DrmDevice`/`KmsPresenter` owns the DRM/KMS present path; NilHAL reports
/// the display capability and the backlight, and `present_frame` honestly
/// returns `BackendUnavailable`.
pub struct LinuxDisplay {
    sysfs_root: PathBuf,
    panel: Option<DetectedPanel>,
}

impl Default for LinuxDisplay {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxDisplay {
    pub fn new() -> Self {
        Self::with_sysfs_root("/sys")
    }

    /// Probe a sysfs tree. Tests use a fake root so absent hardware is
    /// reproducible and nothing under the real `/sys` is touched.
    pub fn with_sysfs_root(root: impl Into<PathBuf>) -> Self {
        let sysfs_root = root.into();
        let panel = detect_panel(&sysfs_root);
        Self { sysfs_root, panel }
    }

    /// The panel detected at construction, if any.
    pub fn detected_panel(&self) -> Option<&DetectedPanel> {
        self.panel.as_ref()
    }

    pub fn sysfs_root(&self) -> &Path {
        &self.sysfs_root
    }

    fn backlight_percent(&self) -> Option<u8> {
        read_backlight_percent(&self.sysfs_root)
    }
}

fn valid_dimension(value: u32) -> bool {
    value > 0 && value <= MAX_PANEL_DIMENSION
}

/// Parse one `/sys/class/drm/<connector>/modes` line, e.g. `1080x2400`.
///
/// Malformed, zero, negative and absurd lines are ignored rather than clamped.
pub fn parse_mode_line(line: &str) -> Option<(u32, u32)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (width, height) = line.split_once('x')?;
    let width = width.trim().parse::<u32>().ok()?;
    let height = height.trim().parse::<u32>().ok()?;
    if !valid_dimension(width) || !valid_dimension(height) {
        return None;
    }
    Some((width, height))
}

/// Detect the panel from sysfs: a connected DRM connector's preferred mode
/// first, then the framebuffer's `virtual_size`.
pub fn detect_panel(sysfs_root: &Path) -> Option<DetectedPanel> {
    detect_drm_panel(sysfs_root).or_else(|| detect_fb_panel(sysfs_root))
}

fn detect_drm_panel(sysfs_root: &Path) -> Option<DetectedPanel> {
    let entries = fs::read_dir(sysfs_root.join("class/drm")).ok()?;
    let mut connectors: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    // Deterministic choice when several connectors are connected.
    connectors.sort();

    for connector in connectors {
        let status = match fs::read_to_string(connector.join("status")) {
            Ok(status) => status,
            // `cardN` and non-connector entries have no `status` file.
            Err(_) => continue,
        };
        if status.trim() != "connected" {
            continue;
        }
        let modes = match fs::read_to_string(connector.join("modes")) {
            Ok(modes) => modes,
            Err(_) => continue,
        };
        for line in modes.lines() {
            if let Some((width, height)) = parse_mode_line(line) {
                return Some(DetectedPanel {
                    width,
                    height,
                    source: connector.join("modes").display().to_string(),
                });
            }
        }
    }
    None
}

fn detect_fb_panel(sysfs_root: &Path) -> Option<DetectedPanel> {
    let path = sysfs_root.join("class/graphics/fb0/virtual_size");
    let raw = fs::read_to_string(&path).ok()?;
    let (width, height) = raw.trim().split_once(',')?;
    let width = width.trim().parse::<u32>().ok()?;
    let height = height.trim().parse::<u32>().ok()?;
    if !valid_dimension(width) || !valid_dimension(height) {
        return None;
    }
    Some(DetectedPanel {
        width,
        height,
        source: path.display().to_string(),
    })
}

/// Read the first usable `/sys/class/backlight/<dev>` as a percentage.
///
/// Returns `None` when there is no backlight, when a value is unreadable, when
/// `max_brightness` is zero, or when `brightness > max_brightness`. Never
/// substitutes a plausible-looking constant.
pub fn read_backlight_percent(sysfs_root: &Path) -> Option<u8> {
    let entries = fs::read_dir(sysfs_root.join("class/backlight")).ok()?;
    let mut devices: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    devices.sort();

    for device in devices {
        let current = match fs::read_to_string(device.join("brightness")) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let maximum = match fs::read_to_string(device.join("max_brightness")) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let (current, maximum) =
            match (current.trim().parse::<u32>(), maximum.trim().parse::<u32>()) {
                (Ok(current), Ok(maximum)) => (current, maximum),
                _ => continue,
            };
        if maximum == 0 || current > maximum {
            continue;
        }
        let percent = (current as u64 * 100 / maximum as u64) as u8;
        return Some(percent.min(100));
    }
    None
}

impl DisplayHal for LinuxDisplay {
    fn get_dimensions(&self) -> (u32, u32) {
        // (0, 0) means "not detected"; it is not a panel measurement.
        self.panel
            .as_ref()
            .map(|panel| (panel.width, panel.height))
            .unwrap_or((0, 0))
    }

    fn get_refresh_rate(&self) -> u32 {
        // sysfs exposes mode names, not vrefresh. 0 is "unknown", never 60.
        0
    }

    fn present_frame(&mut self, _buffer: &[u32]) -> Result<(), HalError> {
        // STUB/SIMULATED previously: returned Ok without touching any
        // framebuffer. Real presentation lives in nilui-gpu's DRM/KMS path.
        Err(HalError::BackendUnavailable(
            "LinuxDisplay::present_frame not implemented: no framebuffer/DRM present performed (use nilui-gpu DrmDevice/KmsPresenter)".into(),
        ))
    }

    fn set_brightness(&mut self, percent: u8) -> Result<(), HalError> {
        let backlight_dir = self.sysfs_root.join("class/backlight");
        if let Ok(entries) = fs::read_dir(&backlight_dir) {
            for entry in entries.flatten() {
                let max_path = entry.path().join("max_brightness");
                let cur_path = entry.path().join("brightness");
                if let Ok(max_str) = fs::read_to_string(&max_path) {
                    if let Ok(max_val) = max_str.trim().parse::<u32>() {
                        if max_val == 0 {
                            continue;
                        }
                        let target = (max_val as u64 * percent as u64 / 100) as u32;
                        return fs::write(&cur_path, target.to_string()).map_err(|e| {
                            HalError::IoError(format!("writing {}: {e}", cur_path.display()))
                        });
                    }
                }
            }
        }
        Err(HalError::DeviceNotFound(format!(
            "no backlight device found in {}",
            backlight_dir.display()
        )))
    }

    fn get_brightness(&self) -> u8 {
        // 0 is also a real reading (backlight off); callers that present this
        // number must check `brightness_status()`.
        self.backlight_percent().unwrap_or(0)
    }

    fn dimensions_status(&self) -> HalValue<(u32, u32)> {
        match &self.panel {
            Some(panel) => HalValue::Available((panel.width, panel.height)),
            None => HalValue::Unavailable,
        }
    }

    fn refresh_rate_status(&self) -> HalValue<u32> {
        // /sys/class/drm/*/modes carries no refresh rate; do not invent 60 Hz.
        HalValue::Unavailable
    }

    fn brightness_status(&self) -> HalValue<u8> {
        match self.backlight_percent() {
            Some(percent) => HalValue::Available(percent),
            None => HalValue::Unavailable,
        }
    }
}

/// Maps a Linux key code to a stable name. Unknown codes are named, never
/// dropped: `Key_<code>` still tells the caller which code arrived.
pub fn key_name(code: u16) -> String {
    let name = match code {
        1 => "Escape",
        2 => "1",
        3 => "2",
        4 => "3",
        5 => "4",
        6 => "5",
        7 => "6",
        8 => "7",
        9 => "8",
        10 => "9",
        11 => "0",
        14 => "Backspace",
        28 => "Enter",
        114 => "VolumeDown",
        115 => "VolumeUp",
        116 => "Power",
        139 => "Menu",
        158 => "Back",
        172 => "Home",
        _ => return format!("Key_{code}"),
    };
    name.to_string()
}

/// Linux input: open the real `/dev/input/event*` nodes and decode evdev
/// records (see `backends/evdev.rs`).
///
/// An empty `poll_events()` means "nothing pending", not "a device was read".
/// `input_status()` says whether any device is actually open. `send_event`
/// remains for synthetic host/test injection and is not device input.
pub struct LinuxInput {
    input_root: PathBuf,
    #[cfg(target_os = "linux")]
    devices: Vec<evdev::EvdevDevice>,
    events: Vec<HalInputEvent>,
}

impl Default for LinuxInput {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxInput {
    pub fn new() -> Self {
        Self::with_input_root("/dev/input")
    }

    pub fn with_input_root(root: impl Into<PathBuf>) -> Self {
        let input_root = root.into();
        #[cfg(target_os = "linux")]
        let devices = evdev::open_all(&input_root);
        Self {
            input_root,
            #[cfg(target_os = "linux")]
            devices,
            events: Vec::new(),
        }
    }

    pub fn input_root(&self) -> &Path {
        &self.input_root
    }

    #[cfg(target_os = "linux")]
    fn drain_devices(&mut self) {
        let mut decoded = Vec::new();
        let mut failed = Vec::new();
        for (index, device) in self.devices.iter_mut().enumerate() {
            if device.drain(&mut decoded).is_err() {
                // Unplugged node: forget it instead of reporting stale input.
                failed.push(index);
            }
        }
        for index in failed.into_iter().rev() {
            self.devices.remove(index);
        }
        self.events.extend(decoded);
    }

    #[cfg(not(target_os = "linux"))]
    fn drain_devices(&mut self) {}
}

impl InputHal for LinuxInput {
    fn poll_events(&mut self) -> Vec<HalInputEvent> {
        self.drain_devices();
        std::mem::take(&mut self.events)
    }

    fn send_event(&mut self, event: HalInputEvent) -> Result<(), HalError> {
        // Synthetic injection, used by hosts and tests; not a device reading.
        self.events.push(event);
        Ok(())
    }

    fn input_status(&self) -> HalValue<InputSource> {
        #[cfg(target_os = "linux")]
        {
            if self.devices.is_empty() {
                return HalValue::Unavailable;
            }
            let devices = self.devices.iter().map(|d| d.info().clone()).collect();
            HalValue::Available(InputSource { devices })
        }
        #[cfg(not(target_os = "linux"))]
        {
            HalValue::Unavailable
        }
    }
}

pub struct LinuxNetwork;

fn parse_dns_servers(contents: &str) -> Vec<String> {
    let mut servers = Vec::new();
    for line in contents.lines() {
        let mut fields = line.split('#').next().unwrap_or("").split_whitespace();
        if fields.next() != Some("nameserver") {
            continue;
        }
        if let Some(value) = fields.next() {
            if value.parse::<IpAddr>().is_ok() && !servers.iter().any(|s| s == value) {
                servers.push(value.to_string());
            }
        }
    }
    servers
}

#[cfg(test)]
mod network_tests {
    use super::*;

    #[test]
    fn dns_parser_accepts_only_unique_ip_nameservers() {
        assert_eq!(parse_dns_servers("nameserver 1.1.1.1\nnameserver 2001:4860::1 # v6\nnameserver bogus\nnameserverx 8.8.8.8\nnameserver 1.1.1.1\n"),
            vec!["1.1.1.1", "2001:4860::1"]);
    }
}

impl NetworkHal for LinuxNetwork {
    fn get_state(&self) -> HalNetworkState {
        let mut is_connected = false;
        let mut active_iface = None;
        let mut conn_type = ConnectionType::None;

        if let Ok(entries) = fs::read_dir("/sys/class/net") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == "lo" {
                    continue;
                }

                let oper_file = entry.path().join("operstate");
                if let Ok(oper) = fs::read_to_string(oper_file) {
                    if oper.trim() == "up" {
                        is_connected = true;
                        active_iface = Some(name.clone());
                        if name.starts_with("wl") || name.starts_with("wlan") {
                            conn_type = ConnectionType::Wifi;
                        } else if name.starts_with("rmnet") || name.starts_with("wwan") {
                            conn_type = ConnectionType::Cellular;
                        } else if name.starts_with("eth")
                            || name.starts_with("en")
                            || name.starts_with("virt")
                        {
                            conn_type = ConnectionType::Ethernet;
                        } else {
                            conn_type = ConnectionType::None;
                        }
                        break;
                    }
                }
            }
        }

        let dns_servers = fs::read_to_string("/etc/resolv.conf")
            .map(|contents| parse_dns_servers(&contents))
            .unwrap_or_default();
        HalNetworkState {
            is_connected,
            active_interface: active_iface,
            connection_type: conn_type,
            ip_address: None,
            dns_servers,
            wifi_ssid: None,
            cellular_carrier: None,
        }
    }
    fn scan_wifi(&mut self) -> Result<Vec<WifiApInfo>, HalError> {
        Err(HalError::UnsupportedOperation(
            "LinuxNetwork::scan_wifi not implemented: no nl80211/wpa_supplicant backend".into(),
        ))
    }
    fn connect_wifi(&mut self, _ssid: &str, _psk: &str) -> Result<(), HalError> {
        let has_wifi = if let Ok(entries) = fs::read_dir("/sys/class/net") {
            entries.flatten().any(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                name.starts_with("wl") || name.starts_with("wlan")
            })
        } else {
            false
        };
        if !has_wifi {
            return Err(HalError::BackendUnavailable(
                "No wireless network interface found in /sys/class/net".into(),
            ));
        }
        Err(HalError::UnsupportedOperation(
            "LinuxNetwork::connect_wifi not implemented: interface present but no association/DHCP backend performed the connection".into(),
        ))
    }
    fn set_cellular_enabled(&mut self, _enabled: bool) -> Result<(), HalError> {
        Err(HalError::UnsupportedOperation(
            "LinuxNetwork::set_cellular_enabled not implemented: no modem backend".into(),
        ))
    }
}

pub struct LinuxPower;

impl PowerHal for LinuxPower {
    fn get_battery_info(&self) -> HalBatteryInfo {
        let psupply = Path::new("/sys/class/power_supply");
        let mut cap = 100u8;
        let mut charging = false;
        let mut status = "Full".to_string();
        let mut temp = 25.0f32;
        let mut volt = 4000u32;
        let mut found_battery = false;

        if psupply.exists() {
            if let Ok(entries) = fs::read_dir(psupply) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Ok(c) = fs::read_to_string(path.join("capacity")) {
                        if let Ok(parsed) = c.trim().parse::<u8>() {
                            cap = parsed;
                            found_battery = true;
                        }
                    }
                    if let Ok(s) = fs::read_to_string(path.join("status")) {
                        status = s.trim().to_string();
                        charging = status.eq_ignore_ascii_case("charging");
                    }
                    if let Ok(t) = fs::read_to_string(path.join("temp")) {
                        if let Ok(raw) = t.trim().parse::<f32>() {
                            temp = raw / 10.0;
                        }
                    }
                    if let Ok(v) = fs::read_to_string(path.join("voltage_now")) {
                        if let Ok(raw) = v.trim().parse::<u32>() {
                            volt = raw / 1000;
                        }
                    }
                }
            }
        }

        if !found_battery {
            // Placeholder values below are NOT a reading. Flag them exactly
            // like BatteryInfoPayload::simulated() so no caller can present
            // 100%/"Full" as live telemetry.
            status = "Unknown [SIMULATED]".into();
        }
        HalBatteryInfo {
            capacity: cap,
            is_charging: charging,
            status,
            voltage_mv: volt,
            temp_c: temp,
            health: if found_battery {
                "Good".into()
            } else {
                "Unknown [SIMULATED]".into()
            },
            is_simulated: !found_battery,
        }
    }
    fn set_screen_timeout(&mut self, _seconds: u32) -> Result<(), HalError> {
        Err(HalError::UnsupportedOperation(
            "LinuxPower::set_screen_timeout not implemented".into(),
        ))
    }
    fn set_performance_mode(&mut self, _mode: PerformanceMode) -> Result<(), HalError> {
        Err(HalError::UnsupportedOperation(
            "LinuxPower::set_performance_mode not implemented: no cpufreq backend".into(),
        ))
    }
    fn acquire_wakelock(&mut self, tag: &str) -> Result<(), HalError> {
        fs::write("/sys/power/wake_lock", tag)
            .map_err(|e| HalError::IoError(format!("writing /sys/power/wake_lock: {e}")))
    }
    fn release_wakelock(&mut self, tag: &str) -> Result<(), HalError> {
        fs::write("/sys/power/wake_unlock", tag)
            .map_err(|e| HalError::IoError(format!("writing /sys/power/wake_unlock: {e}")))
    }
}

pub struct LinuxTelephony;

impl TelephonyHal for LinuxTelephony {
    fn dial(&mut self, number: &str) -> Result<String, HalError> {
        let has_modem = Path::new("/dev/cdc-wdm0").exists()
            || Path::new("/dev/ttyUSB0").exists()
            || Path::new("/dev/smd11").exists()
            || Path::new("/dev/modem").exists();
        if !has_modem {
            return Err(HalError::BackendUnavailable(
                "No physical or virtual cellular modem device found (/dev/cdc-wdm0, /dev/ttyUSB0, /dev/smd11)".into(),
            ));
        }
        Ok(format!("linux_call_{}", number))
    }
    fn hangup(&mut self, _call_id: &str) -> Result<(), HalError> {
        Err(HalError::UnsupportedOperation(
            "LinuxTelephony::hangup not implemented: no modem call-control backend".into(),
        ))
    }
    fn answer(&mut self, _call_id: &str) -> Result<(), HalError> {
        Err(HalError::UnsupportedOperation(
            "LinuxTelephony::answer not implemented: no modem call-control backend".into(),
        ))
    }
    fn send_sms(&mut self, _recipient: &str, _message: &str) -> Result<(), HalError> {
        let has_modem = Path::new("/dev/cdc-wdm0").exists()
            || Path::new("/dev/ttyUSB0").exists()
            || Path::new("/dev/smd11").exists()
            || Path::new("/dev/modem").exists();
        if !has_modem {
            return Err(HalError::BackendUnavailable(
                "No cellular modem device available for SMS transmission".into(),
            ));
        }
        Ok(())
    }
    fn get_call_state(&self) -> CallState {
        CallState::Idle
    }
    fn get_sim_status(&self) -> SimStatus {
        let has_modem = Path::new("/dev/cdc-wdm0").exists()
            || Path::new("/dev/ttyUSB0").exists()
            || Path::new("/dev/smd11").exists()
            || Path::new("/dev/modem").exists();
        SimStatus {
            slot: 1,
            is_ready: has_modem,
            carrier: if has_modem {
                "Linux Modem (oFono/ModemManager)".into()
            } else {
                "No Modem Detected [SIMULATED]".into()
            },
            phone_number: None,
        }
    }
}

pub struct LinuxCamera;

impl CameraHal for LinuxCamera {
    fn open(&mut self, camera_id: u32) -> Result<(), HalError> {
        let dev = format!("/dev/video{}", camera_id);
        if !Path::new(&dev).exists() {
            return Err(HalError::DeviceNotFound(format!(
                "Linux V4L2 camera device {} not found",
                dev
            )));
        }
        Ok(())
    }
    fn capture_frame(&mut self) -> Result<Vec<u8>, HalError> {
        if !Path::new("/dev/video0").exists() {
            return Err(HalError::BackendUnavailable(
                "No Linux V4L2 camera capture device (/dev/video0) available".into(),
            ));
        }
        // Previously returned a 4-byte fake JPEG header. No frame is read.
        Err(HalError::UnsupportedOperation(
            "LinuxCamera::capture_frame not implemented: /dev/video0 present but no V4L2 frame read".into(),
        ))
    }
    fn start_preview(&mut self) -> Result<(), HalError> {
        if !Path::new("/dev/video0").exists() {
            return Err(HalError::BackendUnavailable(
                "Linux V4L2 camera preview device not available".into(),
            ));
        }
        Err(HalError::UnsupportedOperation(
            "LinuxCamera::start_preview not implemented: no V4L2 streaming started".into(),
        ))
    }
    fn stop_preview(&mut self) -> Result<(), HalError> {
        Ok(())
    }
    fn set_torch(&mut self, on: bool) -> Result<(), HalError> {
        let flash_dir = Path::new("/sys/class/leds");
        if flash_dir.exists() {
            if let Ok(entries) = fs::read_dir(flash_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.contains("torch") || name.contains("flash") {
                        let _ =
                            fs::write(entry.path().join("brightness"), if on { "1" } else { "0" });
                        return Ok(());
                    }
                }
            }
        }
        if on {
            return Err(HalError::UnsupportedOperation(
                "No flash/torch LED node found in /sys/class/leds".into(),
            ));
        }
        Ok(())
    }
}

pub struct LinuxAudio;

impl AudioHal for LinuxAudio {
    fn set_master_volume(&mut self, _percent: u8) -> Result<(), HalError> {
        Err(HalError::UnsupportedOperation(
            "LinuxAudio::set_master_volume not implemented: no ALSA mixer backend".into(),
        ))
    }
    fn get_master_volume(&self) -> u8 {
        // Infallible trait getter with no error/flag channel; 80 is a
        // placeholder, documented as simulated in docs/maturity.toml.
        80
    }
    fn play_stream(&mut self, _pcm_samples: &[i16]) -> Result<(), HalError> {
        if !Path::new("/proc/asound").exists() && !Path::new("/dev/snd").exists() {
            return Err(HalError::BackendUnavailable(
                "ALSA sound card (/proc/asound or /dev/snd) not available".into(),
            ));
        }
        Err(HalError::UnsupportedOperation(
            "LinuxAudio::play_stream not implemented: no PCM written to ALSA".into(),
        ))
    }
    fn record_stream(&mut self, _buffer: &mut [i16]) -> Result<usize, HalError> {
        if !Path::new("/proc/asound").exists() && !Path::new("/dev/snd").exists() {
            return Err(HalError::BackendUnavailable(
                "ALSA recording capture device not available".into(),
            ));
        }
        // Previously filled the buffer with silence and reported success.
        Err(HalError::UnsupportedOperation(
            "LinuxAudio::record_stream not implemented: no PCM read from ALSA (silence is not a recording)".into(),
        ))
    }
    fn route_output(&mut self, _route: AudioRoute) -> Result<(), HalError> {
        Err(HalError::UnsupportedOperation(
            "LinuxAudio::route_output not implemented: no ALSA routing backend".into(),
        ))
    }
}

pub struct LinuxBluetooth;

impl BluetoothHal for LinuxBluetooth {
    fn set_powered(&mut self, _powered: bool) -> Result<(), HalError> {
        if !Path::new("/sys/class/bluetooth").exists() {
            return Err(HalError::BackendUnavailable(
                "no Bluetooth adapter found in /sys/class/bluetooth".into(),
            ));
        }
        Err(HalError::UnsupportedOperation(
            "LinuxBluetooth::set_powered not implemented: no rfkill/BlueZ backend".into(),
        ))
    }
    fn start_discovery(&mut self) -> Result<(), HalError> {
        if !Path::new("/sys/class/bluetooth").exists() {
            return Err(HalError::BackendUnavailable(
                "no Bluetooth adapter found in /sys/class/bluetooth".into(),
            ));
        }
        Err(HalError::UnsupportedOperation(
            "LinuxBluetooth::start_discovery not implemented: no BlueZ backend".into(),
        ))
    }
    fn get_paired_devices(&self) -> Vec<BluetoothDeviceEntry> {
        Vec::new()
    }
    fn pair(&mut self, _address: &str) -> Result<(), HalError> {
        if !Path::new("/sys/class/bluetooth").exists() {
            return Err(HalError::BackendUnavailable(
                "no Bluetooth adapter found in /sys/class/bluetooth".into(),
            ));
        }
        Err(HalError::UnsupportedOperation(
            "LinuxBluetooth::pair not implemented: no BlueZ backend".into(),
        ))
    }
}

pub struct LinuxSensors;

impl SensorHal for LinuxSensors {
    fn get_accelerometer(&self) -> (f32, f32, f32) {
        (0.0, 0.0, 0.0)
    }
    fn get_gyroscope(&self) -> (f32, f32, f32) {
        (0.0, 0.0, 0.0)
    }
    fn get_ambient_light(&self) -> f32 {
        0.0
    }
    fn get_proximity(&self) -> bool {
        false
    }
    fn get_gps_coordinates(&self) -> Option<(f64, f64, f32)> {
        None
    }
}

// ─── Capability matrix ──────────────────────────────────────────────────────

/// What the Linux backend can actually report on this machine.
///
/// Every entry is derived from a probe (sysfs read or device open); nothing is
/// marked `Available` because the code path merely exists. The real-tree entry
/// point is `capability_matrix()`; tests call
/// [`capability_matrix_with_roots`] with fake trees.
pub fn capability_matrix() -> CapabilityMatrix {
    capability_matrix_with_roots(Path::new("/sys"), Path::new("/dev/input"))
}

pub fn capability_matrix_with_roots(sysfs_root: &Path, input_root: &Path) -> CapabilityMatrix {
    let display = LinuxDisplay::with_sysfs_root(sysfs_root);
    let mut matrix = CapabilityMatrix::new(crate::backends::BackendType::Linux.to_string());

    let (panel_provenance, panel_detail) = match display.detected_panel() {
        Some(panel) => (
            Provenance::Available,
            format!("{}x{} from {}", panel.width, panel.height, panel.source),
        ),
        None => (
            Provenance::Unavailable,
            format!(
                "no connected DRM connector mode and no readable fb0 virtual_size under {}",
                sysfs_root.display()
            ),
        ),
    };
    matrix = matrix.with("display.panel", panel_provenance, panel_detail);

    matrix = matrix.with(
        "display.refresh",
        Provenance::Unavailable,
        "/sys/class/drm/*/modes exposes mode geometry only, not refresh rate",
    );

    let (brightness_provenance, brightness_detail) = match display.brightness_status() {
        HalValue::Available(percent) => (
            Provenance::Available,
            format!(
                "{percent}% read from {}/class/backlight/*/brightness",
                sysfs_root.display()
            ),
        ),
        _ => (
            Provenance::Unavailable,
            format!(
                "no readable {}/class/backlight/*/{{brightness,max_brightness}}",
                sysfs_root.display()
            ),
        ),
    };
    matrix = matrix.with(
        "display.brightness",
        brightness_provenance,
        brightness_detail,
    );

    matrix = matrix.with(
        "display.present",
        Provenance::Unavailable,
        "nilui-gpu DrmDevice/KmsPresenter owns DRM/KMS presentation; NilHAL does not present frames",
    );

    let input = LinuxInput::with_input_root(input_root);
    let (input_provenance, input_detail) = match input.input_status() {
        HalValue::Available(source) => (
            Provenance::Available,
            format!(
                "{} evdev device(s): {}",
                source.devices.len(),
                source
                    .devices
                    .iter()
                    .map(|d| format!("{} ({})", d.path, d.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        _ => (
            Provenance::Unavailable,
            format!(
                "no readable evdev event device under {}",
                input_root.display()
            ),
        ),
    };
    matrix = matrix.with("input.evdev", input_provenance, input_detail);

    let battery = LinuxPower.get_battery_info();
    let (power_provenance, power_detail) = if battery.is_simulated {
        (
            Provenance::Unavailable,
            "no capacity read from /sys/class/power_supply; returned values are flagged is_simulated"
                .to_string(),
        )
    } else {
        (
            Provenance::Available,
            "capacity read from /sys/class/power_supply".to_string(),
        )
    };
    matrix = matrix.with("power.battery", power_provenance, power_detail);

    let (network_provenance, network_detail) = if fs::read_dir(sysfs_root.join("class/net")).is_ok()
    {
        (
            Provenance::Available,
            format!(
                "link state readable from {}/class/net/*/operstate",
                sysfs_root.display()
            ),
        )
    } else {
        (
            Provenance::Unavailable,
            format!("no readable {}/class/net", sysfs_root.display()),
        )
    };
    matrix = matrix.with("network.link", network_provenance, network_detail);

    let modem = ["/dev/cdc-wdm0", "/dev/ttyUSB0", "/dev/smd11", "/dev/modem"]
        .iter()
        .any(|path| Path::new(path).exists());
    matrix = matrix.with(
        "telephony.modem",
        Provenance::Unavailable,
        if modem {
            "modem device node present, but no call/SMS control backend is implemented"
        } else {
            "no modem device node present"
        },
    );

    matrix = matrix.with(
        "camera.v4l2",
        Provenance::Unavailable,
        if Path::new("/dev/video0").exists() {
            "/dev/video0 present, but no V4L2 capture/preview is implemented"
        } else {
            "no /dev/video0 V4L2 camera node"
        },
    );

    matrix = matrix.with(
        "audio.alsa",
        Provenance::Unavailable,
        "no ALSA PCM/mixer backend; volume getter is a documented placeholder",
    );

    matrix = matrix.with(
        "bluetooth.adapter",
        Provenance::Unavailable,
        if sysfs_root.join("class/bluetooth").exists() {
            "Bluetooth sysfs present, but no BlueZ/rfkill backend is implemented"
        } else {
            "no Bluetooth adapter in /sys/class/bluetooth"
        },
    );

    matrix.with(
        "sensors.*",
        Provenance::Unavailable,
        "no IIO sensor backend; sensor getters return zero/None",
    )
}

#[cfg(test)]
mod linux_backend_tests {
    use super::*;

    #[test]
    fn test_linux_telephony_honest_error_when_modem_absent() {
        let mut tel = LinuxTelephony;
        let sim = tel.get_sim_status();
        assert!(!sim.is_ready);
        assert!(sim.carrier.contains("[SIMULATED]"));
        assert!(tel.dial("+1234567890").is_err());
        assert!(tel.send_sms("+1234567890", "test").is_err());
    }

    #[test]
    fn test_linux_camera_honest_error_when_v4l2_absent() {
        let mut cam = LinuxCamera;
        assert!(cam.open(0).is_err());
        assert!(cam.capture_frame().is_err());
        assert!(cam.start_preview().is_err());
    }

    #[test]
    fn test_linux_audio_honest_error_when_alsa_absent() {
        let audio = LinuxAudio;
        assert_eq!(audio.get_master_volume(), 80);
        #[cfg(not(target_os = "linux"))]
        {
            let mut audio = audio;
            assert!(audio.play_stream(&[1, 2, 3]).is_err());
            let mut buf = [0i16; 64];
            assert!(audio.record_stream(&mut buf).is_err());
        }
    }

    #[test]
    fn test_linux_hal_no_fabricated_success() {
        let mut display = LinuxDisplay::new();
        assert!(display.present_frame(&[0xFFFF_FFFF]).is_err());
        let mut net = LinuxNetwork;
        assert!(net.scan_wifi().is_err());
        assert!(net.connect_wifi("ssid", "psk").is_err());
        assert!(net.set_cellular_enabled(true).is_err());
        let mut power = LinuxPower;
        assert!(power.set_screen_timeout(30).is_err());
        assert!(power
            .set_performance_mode(PerformanceMode::Balanced)
            .is_err());
        let mut bt = LinuxBluetooth;
        assert!(bt.set_powered(true).is_err());
        assert!(bt.start_discovery().is_err());
        assert!(bt.pair("AA:BB:CC:DD:EE:FF").is_err());
        let mut tel = LinuxTelephony;
        assert!(tel.hangup("x").is_err());
        assert!(tel.answer("x").is_err());
    }

    #[test]
    fn test_linux_battery_placeholder_is_flagged_simulated() {
        let info = LinuxPower.get_battery_info();
        if info.is_simulated {
            assert!(info.status.contains("[SIMULATED]"), "got: {}", info.status);
            assert!(info.health.contains("[SIMULATED]"), "got: {}", info.health);
        } else {
            assert!(!info.status.contains("[SIMULATED]"));
        }
    }

    #[test]
    fn test_linux_sensors_honest_zero_fallbacks() {
        let sensors = LinuxSensors;
        assert_eq!(sensors.get_accelerometer(), (0.0, 0.0, 0.0));
        assert_eq!(sensors.get_gyroscope(), (0.0, 0.0, 0.0));
        assert_eq!(sensors.get_ambient_light(), 0.0);
        assert!(!sensors.get_proximity());
        assert_eq!(sensors.get_gps_coordinates(), None);
    }

    // ─── Fake sysfs trees ───────────────────────────────────────────────────

    struct FakeSysfs(std::path::PathBuf);

    impl FakeSysfs {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "nilhal-sysfs-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, relative: &str, contents: &str) {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
        }

        fn root(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for FakeSysfs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // ─── Display provenance ─────────────────────────────────────────────────

    #[test]
    fn display_reports_unavailable_without_sysfs() {
        let tree = FakeSysfs::new("display-absent");
        let display = LinuxDisplay::with_sysfs_root(tree.root());

        assert_eq!(display.dimensions_status(), HalValue::Unavailable);
        assert_eq!(display.refresh_rate_status(), HalValue::Unavailable);
        assert_eq!(
            display.get_dimensions(),
            (0, 0),
            "an unprobed panel must be unknown, not 1080x2400"
        );
        assert_eq!(display.get_refresh_rate(), 0, "not a 60 Hz claim");
        assert!(display.detected_panel().is_none());
    }

    #[test]
    fn display_reads_only_a_connected_drm_mode() {
        let tree = FakeSysfs::new("display-drm");
        // Sorted first, but disconnected: must be skipped.
        tree.write("class/drm/card0-DP-1/status", "disconnected\n");
        tree.write("class/drm/card0-DP-1/modes", "1920x1080\n");
        tree.write("class/drm/card0-DSI-1/status", "connected\n");
        tree.write(
            "class/drm/card0-DSI-1/modes",
            "garbage\n1080x2400\n720x1280\n",
        );

        let display = LinuxDisplay::with_sysfs_root(tree.root());
        assert_eq!(
            display.dimensions_status(),
            HalValue::Available((1080, 2400))
        );
        assert_eq!(display.get_dimensions(), (1080, 2400));
        let panel = display.detected_panel().expect("panel detected");
        assert!(
            panel.source.ends_with("card0-DSI-1/modes"),
            "{}",
            panel.source
        );
    }

    #[test]
    fn display_falls_back_to_framebuffer_virtual_size() {
        let tree = FakeSysfs::new("display-fb");
        tree.write("class/drm/card0-DSI-1/status", "connected\n");
        tree.write("class/drm/card0-DSI-1/modes", "not-a-mode\n");
        tree.write("class/graphics/fb0/virtual_size", "720,1280\n");

        let display = LinuxDisplay::with_sysfs_root(tree.root());
        assert_eq!(
            display.dimensions_status(),
            HalValue::Available((720, 1280))
        );
        assert_eq!(display.get_dimensions(), (720, 1280));
    }

    #[test]
    fn display_ignores_malformed_sysfs_instead_of_clamping() {
        let tree = FakeSysfs::new("display-malformed");
        tree.write("class/drm/card0-DSI-1/status", "connected\n");
        tree.write(
            "class/drm/card0-DSI-1/modes",
            "0x0\n-1x5\n1920x\ntenxten\n99999x1\n",
        );
        tree.write("class/graphics/fb0/virtual_size", "junk\n");

        let display = LinuxDisplay::with_sysfs_root(tree.root());
        assert_eq!(display.dimensions_status(), HalValue::Unavailable);
        assert_eq!(display.get_dimensions(), (0, 0));
        assert!(display.detected_panel().is_none());
    }

    #[test]
    fn display_requires_connected_status_not_just_a_mode() {
        let tree = FakeSysfs::new("display-status");
        tree.write("class/drm/card0-DSI-1/status", "disconnected\n");
        tree.write("class/drm/card0-DSI-1/modes", "1080x2400\n");

        let display = LinuxDisplay::with_sysfs_root(tree.root());
        assert_eq!(display.dimensions_status(), HalValue::Unavailable);
    }

    // ─── Brightness provenance ──────────────────────────────────────────────

    #[test]
    fn brightness_is_unavailable_not_80_without_a_backlight() {
        let tree = FakeSysfs::new("backlight-absent");
        let mut display = LinuxDisplay::with_sysfs_root(tree.root());

        assert_eq!(display.brightness_status(), HalValue::Unavailable);
        assert_eq!(
            display.get_brightness(),
            0,
            "a missing backlight must not read as 80%"
        );

        // set_brightness must fail when there is no node, and must not write
        // anywhere else.
        assert!(display.set_brightness(50).is_err());
    }

    #[test]
    fn brightness_reads_the_sysfs_percentage() {
        let tree = FakeSysfs::new("backlight-present");
        tree.write("class/backlight/panel0/max_brightness", "255\n");
        tree.write("class/backlight/panel0/brightness", "64\n");

        let display = LinuxDisplay::with_sysfs_root(tree.root());
        assert_eq!(display.brightness_status(), HalValue::Available(25));
        assert_eq!(display.get_brightness(), 25);
    }

    #[test]
    fn brightness_ignores_zero_max_out_of_range_and_unreadable_devices() {
        let tree = FakeSysfs::new("backlight-malformed");
        // Present but with no readable attribute files at all.
        fs::create_dir_all(tree.root().join("class/backlight/empty")).unwrap();
        tree.write("class/backlight/bad/max_brightness", "0\n");
        tree.write("class/backlight/bad/brightness", "0\n");
        tree.write("class/backlight/worse/max_brightness", "100\n");
        tree.write("class/backlight/worse/brightness", "200\n");

        let display = LinuxDisplay::with_sysfs_root(tree.root());
        assert_eq!(display.brightness_status(), HalValue::Unavailable);
        assert_eq!(display.get_brightness(), 0);
    }

    #[test]
    fn set_brightness_writes_only_the_injected_tree() {
        let tree = FakeSysfs::new("backlight-write");
        tree.write("class/backlight/panel0/max_brightness", "200\n");
        tree.write("class/backlight/panel0/brightness", "0\n");

        let mut display = LinuxDisplay::with_sysfs_root(tree.root());
        display.set_brightness(50).unwrap();
        let written =
            fs::read_to_string(tree.root().join("class/backlight/panel0/brightness")).unwrap();
        assert_eq!(written, "100");
        assert_eq!(display.brightness_status(), HalValue::Available(50));
    }

    // ─── Input provenance ───────────────────────────────────────────────────

    #[test]
    fn input_without_devices_is_unavailable_and_invents_no_events() {
        let tree = FakeSysfs::new("input-absent");
        let mut input = LinuxInput::with_input_root(tree.root());

        assert_eq!(input.input_status(), HalValue::Unavailable);
        assert!(input.poll_events().is_empty());
        assert_eq!(input.input_status(), HalValue::Unavailable);
    }

    #[test]
    fn injected_events_do_not_claim_device_provenance() {
        let tree = FakeSysfs::new("input-injection");
        let mut input = LinuxInput::with_input_root(tree.root());
        input
            .send_event(HalInputEvent::KeyDown {
                code: 28,
                name: "Enter".to_string(),
            })
            .unwrap();

        assert_eq!(input.poll_events().len(), 1);
        assert!(
            input.input_status().is_unavailable(),
            "synthetic injection is not a device reading"
        );
    }

    // ─── Capability matrix ──────────────────────────────────────────────────

    #[test]
    fn capability_matrix_reports_absent_hardware_as_unavailable() {
        let tree = FakeSysfs::new("capabilities-absent");
        let input = FakeSysfs::new("capabilities-input-absent");
        let matrix = capability_matrix_with_roots(tree.root(), input.root());

        assert_eq!(
            matrix.provenance("display.panel"),
            Some(Provenance::Unavailable)
        );
        assert_eq!(
            matrix.provenance("display.brightness"),
            Some(Provenance::Unavailable)
        );
        assert_eq!(
            matrix.provenance("input.evdev"),
            Some(Provenance::Unavailable)
        );
        assert_eq!(
            matrix.provenance("display.present"),
            Some(Provenance::Unavailable)
        );
        assert!(!matrix.is_available("display.panel"));
        assert!(!matrix.is_available("display.brightness"));
        assert!(!matrix.is_available("input.evdev"));
        // Every entry must have a reason attached.
        assert!(matrix.entries.iter().all(|entry| !entry.detail.is_empty()));
    }

    #[test]
    fn capability_matrix_reports_detected_hardware_as_available() {
        let tree = FakeSysfs::new("capabilities-present");
        tree.write("class/drm/card0-DSI-1/status", "connected\n");
        tree.write("class/drm/card0-DSI-1/modes", "1080x2400\n");
        tree.write("class/backlight/panel0/max_brightness", "100\n");
        tree.write("class/backlight/panel0/brightness", "40\n");
        let input = FakeSysfs::new("capabilities-input-present");

        let matrix = capability_matrix_with_roots(tree.root(), input.root());
        assert_eq!(
            matrix.provenance("display.panel"),
            Some(Provenance::Available)
        );
        assert_eq!(
            matrix.provenance("display.brightness"),
            Some(Provenance::Available)
        );
        assert_eq!(
            matrix.provenance("input.evdev"),
            Some(Provenance::Unavailable)
        );
        assert!(matrix
            .entries
            .iter()
            .any(|e| e.subsystem == "display.panel" && e.detail.contains("1080x2400")));
    }
}
