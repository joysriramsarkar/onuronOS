// services/telephonyd/src/cell_broadcast.rs — CAP v1.2 & 3GPP Cell-Broadcast Alert Engine
//
// Parses OASIS Common Alerting Protocol (CAP 1.2) XML & JSON feeds (including Indian
// NDMA Sachet / DoT Cell Broadcast alerts and global CMAS/ETWS alerts), classifies 3GPP
// TS 23.041 message identifiers, enforces expiry & deduplication, and persists alerts
// atomically to disk.

use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_CB_STORE_PATH: &str = "/data/telephony/cell_broadcast_alerts.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AlertPriority {
    Test,
    Advisory,
    High,
    CriticalOverride,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CbsChannelClass {
    IndiaSachetPresidential,
    EtwsEarthquakeTsunami,
    ExtremeThreat,
    SevereThreat,
    ChildAbductionAmber,
    RequiredMonthlyTest,
    ExerciseAlert,
    PublicSafetyAdvisory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapStatus {
    Actual,
    Exercise,
    System,
    Test,
    Draft,
    Unknown,
}

impl CapStatus {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "actual" => Self::Actual,
            "exercise" => Self::Exercise,
            "system" => Self::System,
            "test" => Self::Test,
            "draft" => Self::Draft,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapMsgType {
    Alert,
    Update,
    Cancel,
    Ack,
    Error,
    Unknown,
}

impl CapMsgType {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "alert" => Self::Alert,
            "update" => Self::Update,
            "cancel" => Self::Cancel,
            "ack" => Self::Ack,
            "error" => Self::Error,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CapSeverity {
    Unknown,
    Minor,
    Moderate,
    Severe,
    Extreme,
}

impl CapSeverity {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "extreme" => Self::Extreme,
            "severe" => Self::Severe,
            "moderate" => Self::Moderate,
            "minor" => Self::Minor,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CapUrgency {
    Unknown,
    Past,
    Future,
    Expected,
    Immediate,
}

impl CapUrgency {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "immediate" => Self::Immediate,
            "expected" => Self::Expected,
            "future" => Self::Future,
            "past" => Self::Past,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CapCertainty {
    Unknown,
    Unlikely,
    Possible,
    Likely,
    Observed,
}

impl CapCertainty {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "observed" => Self::Observed,
            "likely" => Self::Likely,
            "possible" => Self::Possible,
            "unlikely" => Self::Unlikely,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CapKeyValue {
    #[serde(alias = "valueName")]
    pub value_name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CapArea {
    #[serde(alias = "areaDesc")]
    pub area_desc: String,
    #[serde(default)]
    pub polygons: Vec<String>,
    #[serde(default)]
    pub circles: Vec<String>,
    #[serde(default, alias = "geocode")]
    pub geocodes: Vec<CapKeyValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CapInfo {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub urgency: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub certainty: String,
    #[serde(default)]
    pub effective: Option<String>,
    #[serde(default)]
    pub expires: Option<String>,
    #[serde(default, alias = "senderName")]
    pub sender_name: Option<String>,
    #[serde(default)]
    pub headline: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub instruction: Option<String>,
    #[serde(default, alias = "parameter")]
    pub parameters: Vec<CapKeyValue>,
    #[serde(default, alias = "area")]
    pub areas: Vec<CapArea>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapAlert {
    pub identifier: String,
    pub sender: String,
    pub sent: String,
    #[serde(default)]
    pub status: String,
    #[serde(default, alias = "msgType")]
    pub msg_type: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub references: Option<String>,
    #[serde(default, alias = "cbsChannel")]
    pub cbs_channel: Option<u16>,
    #[serde(default)]
    pub infos: Vec<CapInfo>,
}

impl CapAlert {
    /// Select the primary `<info>` block (preferring `en-IN` / `en`, otherwise first available).
    pub fn primary_info(&self) -> Option<&CapInfo> {
        self.infos
            .iter()
            .find(|i| {
                i.language
                    .as_deref()
                    .map(|l| l.to_ascii_lowercase().starts_with("en"))
                    .unwrap_or(false)
            })
            .or_else(|| self.infos.first())
    }

    pub fn parsed_status(&self) -> CapStatus {
        CapStatus::from_str_lossy(&self.status)
    }

    pub fn parsed_msg_type(&self) -> CapMsgType {
        CapMsgType::from_str_lossy(&self.msg_type)
    }

    pub fn severity(&self) -> CapSeverity {
        self.primary_info()
            .map(|i| CapSeverity::from_str_lossy(&i.severity))
            .unwrap_or(CapSeverity::Unknown)
    }

    pub fn urgency(&self) -> CapUrgency {
        self.primary_info()
            .map(|i| CapUrgency::from_str_lossy(&i.urgency))
            .unwrap_or(CapUrgency::Unknown)
    }

    pub fn certainty(&self) -> CapCertainty {
        self.primary_info()
            .map(|i| CapCertainty::from_str_lossy(&i.certainty))
            .unwrap_or(CapCertainty::Unknown)
    }

    /// Resolve the 3GPP CBS message identifier (channel) from explicit field, `<parameter>`, or severity.
    pub fn resolved_cbs_channel(&self) -> u16 {
        if let Some(ch) = self.cbs_channel {
            return ch;
        }
        for info in &self.infos {
            for param in &info.parameters {
                let key = param.value_name.trim().to_ascii_uppercase();
                if matches!(
                    key.as_str(),
                    "CBS_CHANNEL" | "3GPP_CBS_ID" | "CBS_MESSAGE_ID" | "CHANNEL"
                ) {
                    if let Ok(ch) = param.value.trim().parse::<u16>() {
                        return ch;
                    }
                }
            }
        }
        match self.parsed_status() {
            CapStatus::Test => return 4380,
            CapStatus::Exercise => return 4381,
            _ => {}
        }
        match (self.severity(), self.urgency()) {
            (CapSeverity::Extreme, CapUrgency::Immediate) => 4370,
            (CapSeverity::Extreme, _) => 4371,
            (CapSeverity::Severe, _) => 4373,
            _ => 4383,
        }
    }

    pub fn area_descriptions(&self) -> Vec<String> {
        let mut out = Vec::new();
        for info in &self.infos {
            for area in &info.areas {
                let desc = area.area_desc.trim();
                if !desc.is_empty() && !out.iter().any(|existing| existing == desc) {
                    out.push(desc.to_string());
                }
            }
        }
        out
    }

    pub fn sent_unix(&self) -> Option<u64> {
        parse_iso8601_to_unix_secs(&self.sent).ok()
    }

    pub fn expires_unix(&self) -> Option<u64> {
        self.infos
            .iter()
            .filter_map(|i| i.expires.as_deref())
            .filter_map(|s| parse_iso8601_to_unix_secs(s).ok())
            .max()
    }
}

pub fn classify_cbs_channel(channel: u16) -> (CbsChannelClass, AlertPriority) {
    match channel {
        4352..=4354 => (
            CbsChannelClass::EtwsEarthquakeTsunami,
            AlertPriority::CriticalOverride,
        ),
        4355 => (CbsChannelClass::RequiredMonthlyTest, AlertPriority::Test),
        4370 => (
            CbsChannelClass::IndiaSachetPresidential,
            AlertPriority::CriticalOverride,
        ),
        4371..=4372 => (
            CbsChannelClass::ExtremeThreat,
            AlertPriority::CriticalOverride,
        ),
        4373..=4378 => (CbsChannelClass::SevereThreat, AlertPriority::High),
        4379 => (CbsChannelClass::ChildAbductionAmber, AlertPriority::High),
        4380 => (CbsChannelClass::RequiredMonthlyTest, AlertPriority::Test),
        4381 => (CbsChannelClass::ExerciseAlert, AlertPriority::Test),
        _ => (
            CbsChannelClass::PublicSafetyAdvisory,
            AlertPriority::Advisory,
        ),
    }
}

pub fn compute_alert_priority(alert: &CapAlert, channel: u16) -> AlertPriority {
    if matches!(alert.parsed_status(), CapStatus::Test | CapStatus::Exercise) {
        return AlertPriority::Test;
    }
    let (_, ch_prio) = classify_cbs_channel(channel);
    let cap_prio = match (alert.severity(), alert.urgency()) {
        (CapSeverity::Extreme, CapUrgency::Immediate | CapUrgency::Expected) => {
            AlertPriority::CriticalOverride
        }
        (CapSeverity::Extreme, _) | (CapSeverity::Severe, CapUrgency::Immediate) => {
            AlertPriority::High
        }
        _ => AlertPriority::Advisory,
    };
    ch_prio.max(cap_prio)
}

/// Convert civil calendar date to days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Parse an ISO-8601 / RFC-3339 timestamp (e.g. `2026-12-02T12:00:00+05:30` or `Z`) into Unix seconds.
pub fn parse_iso8601_to_unix_secs(input: &str) -> Result<u64, String> {
    let s = input.trim();
    if s.len() < 20 {
        return Err(format!("ISO-8601 timestamp too short: '{}'", input));
    }
    // Every field below is sliced at fixed byte offsets. Reject non-ASCII up
    // front: otherwise a multi-byte character straddling one of those offsets
    // makes the slice panic instead of returning an error.
    if !s.is_ascii() {
        return Err(format!("ISO-8601 timestamp must be ASCII: '{}'", input));
    }

    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b't') {
        return Err(format!("Invalid ISO-8601 date separator in '{}'", input));
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return Err(format!("Invalid ISO-8601 time separator in '{}'", input));
    }

    let year: i64 = s[0..4]
        .parse()
        .map_err(|_| format!("Invalid year in '{}'", input))?;
    let month: i64 = s[5..7]
        .parse()
        .map_err(|_| format!("Invalid month in '{}'", input))?;
    let day: i64 = s[8..10]
        .parse()
        .map_err(|_| format!("Invalid day in '{}'", input))?;
    let hour: i64 = s[11..13]
        .parse()
        .map_err(|_| format!("Invalid hour in '{}'", input))?;
    let minute: i64 = s[14..16]
        .parse()
        .map_err(|_| format!("Invalid minute in '{}'", input))?;
    let second: i64 = s[17..19]
        .parse()
        .map_err(|_| format!("Invalid second in '{}'", input))?;

    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return Err(format!("Calendar date out of range in '{}'", input));
    }
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return Err(format!("Time of day out of range in '{}'", input));
    }

    let mut tz_rest = &s[19..];
    if let Some(after_dot) = tz_rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if frac_len == 0 {
            return Err(format!("Empty fractional seconds in '{}'", input));
        }
        tz_rest = &after_dot[frac_len..];
    }

    let offset_secs: i64 = if tz_rest.eq_ignore_ascii_case("Z") {
        0
    } else if tz_rest.starts_with('+') || tz_rest.starts_with('-') {
        let sign = if tz_rest.starts_with('-') { -1 } else { 1 };
        let off = &tz_rest[1..];
        let (oh_str, om_str) = if let Some((h, m)) = off.split_once(':') {
            (h, m)
        } else if off.len() == 4 {
            (&off[0..2], &off[2..4])
        } else {
            return Err(format!("Invalid timezone offset in '{}'", input));
        };
        let oh: i64 = oh_str
            .parse()
            .map_err(|_| format!("Invalid offset hours in '{}'", input))?;
        let om: i64 = om_str
            .parse()
            .map_err(|_| format!("Invalid offset minutes in '{}'", input))?;
        if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
            return Err(format!("Timezone offset out of range in '{}'", input));
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return Err(format!("Missing timezone designator in '{}'", input));
    };

    let days = days_from_civil(year, month, day);
    let local_secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    let utc_secs = local_secs - offset_secs;
    if utc_secs < 0 {
        return Err(format!("Timestamp precedes Unix epoch: '{}'", input));
    }
    Ok(utc_secs as u64)
}

// ---------------------------------------------------------------------------
// JSON deserialization helpers (supporting both OASIS CAP JSON & NDMA Sachet)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany<T> {
    One(T),
    Many(Vec<T>),
}

fn deserialize_one_or_many<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(match Option::<OneOrMany<T>>::deserialize(deserializer)? {
        Some(OneOrMany::One(item)) => vec![item],
        Some(OneOrMany::Many(items)) => items,
        None => Vec::new(),
    })
}

#[derive(Deserialize)]
struct CapAreaJson {
    #[serde(default, alias = "areaDesc")]
    area_desc: String,
    #[serde(
        default,
        alias = "polygon",
        deserialize_with = "deserialize_one_or_many"
    )]
    polygons: Vec<String>,
    #[serde(
        default,
        alias = "circle",
        deserialize_with = "deserialize_one_or_many"
    )]
    circles: Vec<String>,
    #[serde(
        default,
        alias = "geocode",
        deserialize_with = "deserialize_one_or_many"
    )]
    geocodes: Vec<CapKeyValue>,
}

#[derive(Deserialize)]
struct CapInfoJson {
    #[serde(default)]
    language: Option<String>,
    #[serde(
        default,
        alias = "category",
        deserialize_with = "deserialize_one_or_many"
    )]
    categories: Vec<String>,
    #[serde(default)]
    event: String,
    #[serde(default)]
    urgency: String,
    #[serde(default)]
    severity: String,
    #[serde(default)]
    certainty: String,
    #[serde(default)]
    effective: Option<String>,
    #[serde(default)]
    expires: Option<String>,
    #[serde(default, alias = "senderName")]
    sender_name: Option<String>,
    #[serde(default)]
    headline: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    instruction: Option<String>,
    #[serde(
        default,
        alias = "parameter",
        deserialize_with = "deserialize_one_or_many"
    )]
    parameters: Vec<CapKeyValue>,
    #[serde(default, alias = "area", deserialize_with = "deserialize_one_or_many")]
    areas: Vec<CapAreaJson>,
}

#[derive(Deserialize)]
struct CapAlertJson {
    identifier: String,
    sender: String,
    sent: String,
    #[serde(default)]
    status: String,
    #[serde(default, alias = "msgType")]
    msg_type: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    references: Option<String>,
    #[serde(default, alias = "cbsChannel")]
    cbs_channel: Option<u16>,
    #[serde(
        default,
        alias = "info",
        alias = "infos",
        deserialize_with = "deserialize_one_or_many"
    )]
    info: Vec<CapInfoJson>,
}

pub fn parse_cap_json(input: &str) -> Result<CapAlert, String> {
    let raw: CapAlertJson =
        serde_json::from_str(input.trim()).map_err(|e| format!("Invalid CAP JSON: {}", e))?;

    if raw.identifier.trim().is_empty() || raw.sender.trim().is_empty() {
        return Err("CAP JSON missing required 'identifier' or 'sender'".to_string());
    }
    if raw.sent.trim().is_empty() {
        return Err("CAP JSON missing required 'sent' timestamp".to_string());
    }

    let infos = raw
        .info
        .into_iter()
        .map(|i| CapInfo {
            language: i.language,
            categories: i.categories,
            event: i.event,
            urgency: i.urgency,
            severity: i.severity,
            certainty: i.certainty,
            effective: i.effective,
            expires: i.expires,
            sender_name: i.sender_name,
            headline: i.headline,
            description: i.description,
            instruction: i.instruction,
            parameters: i.parameters,
            areas: i
                .areas
                .into_iter()
                .map(|a| CapArea {
                    area_desc: a.area_desc,
                    polygons: a.polygons,
                    circles: a.circles,
                    geocodes: a.geocodes,
                })
                .collect(),
        })
        .collect();

    Ok(CapAlert {
        identifier: raw.identifier.trim().to_string(),
        sender: raw.sender.trim().to_string(),
        sent: raw.sent.trim().to_string(),
        status: if raw.status.trim().is_empty() {
            "Actual".to_string()
        } else {
            raw.status.trim().to_string()
        },
        msg_type: if raw.msg_type.trim().is_empty() {
            "Alert".to_string()
        } else {
            raw.msg_type.trim().to_string()
        },
        scope: if raw.scope.trim().is_empty() {
            "Public".to_string()
        } else {
            raw.scope.trim().to_string()
        },
        references: raw.references.map(|r| r.trim().to_string()),
        cbs_channel: raw.cbs_channel,
        infos,
    })
}

// ---------------------------------------------------------------------------
// Zero-dependency CAP 1.2 XML parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum XmlNode {
    Element {
        name: String,
        children: Vec<XmlNode>,
        text: String,
    },
}

fn local_tag_name(raw_name: &str) -> String {
    let trimmed = raw_name.trim();
    match trimmed.rsplit_once(':') {
        Some((_, local)) => local.to_string(),
        None => trimmed.to_string(),
    }
}

fn unescape_xml(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            match entity {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    if let Ok(cp) = u32::from_str_radix(&entity[2..], 16) {
                        if let Some(ch) = char::from_u32(cp) {
                            out.push(ch);
                        }
                    }
                }
                _ if entity.starts_with('#') => {
                    if let Ok(cp) = entity[1..].parse::<u32>() {
                        if let Some(ch) = char::from_u32(cp) {
                            out.push(ch);
                        }
                    }
                }
                _ => {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn find_tag_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut in_quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate() {
        match in_quote {
            Some(q) if b == q => in_quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => in_quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn parse_xml_document(input: &str) -> Result<XmlNode, String> {
    let mut s = input.trim_start_matches('\u{FEFF}').trim();
    let mut stack: Vec<(String, Vec<XmlNode>, String)> = Vec::new();
    let mut root: Option<XmlNode> = None;

    while !s.is_empty() {
        if let Some(lt) = s.find('<') {
            let text_chunk = &s[..lt];
            if !text_chunk.is_empty() {
                if let Some(top) = stack.last_mut() {
                    top.2.push_str(&unescape_xml(text_chunk));
                } else if !text_chunk.trim().is_empty() {
                    return Err("Unexpected text outside XML root element".to_string());
                }
            }
            s = &s[lt..];

            if s.starts_with("<!--") {
                let end = s
                    .find("-->")
                    .ok_or_else(|| "Unterminated XML comment".to_string())?;
                s = &s[end + 3..];
                continue;
            }
            if s.starts_with("<![CDATA[") {
                let end = s
                    .find("]]>")
                    .ok_or_else(|| "Unterminated XML CDATA section".to_string())?;
                let cdata = &s[9..end];
                if let Some(top) = stack.last_mut() {
                    top.2.push_str(cdata);
                }
                s = &s[end + 3..];
                continue;
            }
            if s.starts_with("<?") {
                let end = s
                    .find("?>")
                    .ok_or_else(|| "Unterminated XML processing instruction".to_string())?;
                s = &s[end + 2..];
                continue;
            }
            if s.starts_with("<!") {
                let end =
                    find_tag_end(s).ok_or_else(|| "Unterminated XML declaration".to_string())?;
                s = &s[end + 1..];
                continue;
            }

            let tag_end = find_tag_end(s).ok_or_else(|| "Unterminated XML tag".to_string())?;
            let inner = s[1..tag_end].trim();
            s = &s[tag_end + 1..];

            if let Some(close_raw) = inner.strip_prefix('/') {
                let close_name = local_tag_name(close_raw);
                let (open_name, children, text) = stack
                    .pop()
                    .ok_or_else(|| format!("Unexpected closing tag </{}>", close_name))?;
                if open_name != close_name {
                    return Err(format!(
                        "Mismatched XML closing tag: expected </{}>, got </{}>",
                        open_name, close_name
                    ));
                }
                let node = XmlNode::Element {
                    name: open_name,
                    children,
                    text: text.trim().to_string(),
                };
                if let Some(parent) = stack.last_mut() {
                    parent.1.push(node);
                } else {
                    if root.is_some() {
                        return Err("Multiple XML root elements".to_string());
                    }
                    root = Some(node);
                }
            } else {
                let self_closing = inner.ends_with('/');
                let header = if self_closing {
                    inner[..inner.len() - 1].trim()
                } else {
                    inner
                };
                let raw_name = header
                    .split(|c: char| c.is_ascii_whitespace())
                    .next()
                    .unwrap_or("");
                if raw_name.is_empty() {
                    return Err("Empty XML tag name".to_string());
                }
                let name = local_tag_name(raw_name);
                if self_closing {
                    let node = XmlNode::Element {
                        name,
                        children: Vec::new(),
                        text: String::new(),
                    };
                    if let Some(parent) = stack.last_mut() {
                        parent.1.push(node);
                    } else {
                        root = Some(node);
                    }
                } else {
                    stack.push((name, Vec::new(), String::new()));
                }
            }
        } else {
            if !s.trim().is_empty() {
                if let Some(top) = stack.last_mut() {
                    top.2.push_str(&unescape_xml(s));
                } else {
                    return Err("Trailing text outside XML root element".to_string());
                }
            }
            break;
        }
    }

    if let Some((unclosed, _, _)) = stack.pop() {
        return Err(format!("Unclosed XML tag <{}>", unclosed));
    }

    root.ok_or_else(|| "Empty XML document".to_string())
}

fn child_text(node: &XmlNode, tag: &str) -> Option<String> {
    let XmlNode::Element { children, .. } = node;
    children.iter().find_map(|c| {
        let XmlNode::Element { name, text, .. } = c;
        if name == tag && !text.is_empty() {
            Some(text.clone())
        } else {
            None
        }
    })
}

fn parse_kv_node(node: &XmlNode) -> Option<CapKeyValue> {
    let value_name = child_text(node, "valueName")?;
    let value = child_text(node, "value").unwrap_or_default();
    Some(CapKeyValue { value_name, value })
}

fn parse_area_node(node: &XmlNode) -> CapArea {
    let XmlNode::Element { children, .. } = node;
    let mut area = CapArea::default();
    for child in children {
        let XmlNode::Element { name, text, .. } = child;
        match name.as_str() {
            "areaDesc" => area.area_desc = text.clone(),
            "polygon" if !text.is_empty() => area.polygons.push(text.clone()),
            "circle" if !text.is_empty() => area.circles.push(text.clone()),
            "geocode" => {
                if let Some(kv) = parse_kv_node(child) {
                    area.geocodes.push(kv);
                }
            }
            _ => {}
        }
    }
    area
}

fn parse_info_node(node: &XmlNode) -> CapInfo {
    let XmlNode::Element { children, .. } = node;
    let mut info = CapInfo::default();
    for child in children {
        let XmlNode::Element { name, text, .. } = child;
        match name.as_str() {
            "language" if !text.is_empty() => info.language = Some(text.clone()),
            "category" if !text.is_empty() => info.categories.push(text.clone()),
            "event" => info.event = text.clone(),
            "urgency" => info.urgency = text.clone(),
            "severity" => info.severity = text.clone(),
            "certainty" => info.certainty = text.clone(),
            "effective" if !text.is_empty() => info.effective = Some(text.clone()),
            "expires" if !text.is_empty() => info.expires = Some(text.clone()),
            "senderName" if !text.is_empty() => info.sender_name = Some(text.clone()),
            "headline" if !text.is_empty() => info.headline = Some(text.clone()),
            "description" if !text.is_empty() => info.description = Some(text.clone()),
            "instruction" if !text.is_empty() => info.instruction = Some(text.clone()),
            "parameter" => {
                if let Some(kv) = parse_kv_node(child) {
                    info.parameters.push(kv);
                }
            }
            "area" => info.areas.push(parse_area_node(child)),
            _ => {}
        }
    }
    info
}

/// Parse an OASIS CAP 1.2 XML document (including Indian NDMA Sachet feeds).
pub fn parse_cap_xml(input: &str) -> Result<CapAlert, String> {
    let root = parse_xml_document(input)?;
    let XmlNode::Element { name, children, .. } = &root;
    if name != "alert" {
        return Err(format!("Expected CAP root element <alert>, got <{}>", name));
    }

    let identifier = child_text(&root, "identifier")
        .ok_or_else(|| "CAP XML missing required <identifier>".to_string())?;
    let sender = child_text(&root, "sender")
        .ok_or_else(|| "CAP XML missing required <sender>".to_string())?;
    let sent =
        child_text(&root, "sent").ok_or_else(|| "CAP XML missing required <sent>".to_string())?;
    let status = child_text(&root, "status").unwrap_or_else(|| "Actual".to_string());
    let msg_type = child_text(&root, "msgType").unwrap_or_else(|| "Alert".to_string());
    let scope = child_text(&root, "scope").unwrap_or_else(|| "Public".to_string());
    let references = child_text(&root, "references");

    let mut infos = Vec::new();
    for child in children {
        let XmlNode::Element { name, .. } = child;
        if name == "info" {
            infos.push(parse_info_node(child));
        }
    }

    Ok(CapAlert {
        identifier,
        sender,
        sent,
        status,
        msg_type,
        scope,
        references,
        cbs_channel: None,
        infos,
    })
}

/// Parse either CAP 1.2 XML or CAP JSON automatically.
pub fn parse_cap_alert(input: &str) -> Result<CapAlert, String> {
    let trimmed = input.trim_start_matches('\u{FEFF}').trim_start();
    if trimmed.starts_with('<') {
        parse_cap_xml(trimmed)
    } else if trimmed.starts_with('{') {
        parse_cap_json(trimmed)
    } else {
        Err("Unrecognized CAP payload format (expected XML '<alert>' or JSON object)".to_string())
    }
}

// ---------------------------------------------------------------------------
// Persistent Cell-Broadcast Store with Deduplication, Expiry & Area Filtering
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAlert {
    pub alert: CapAlert,
    pub cbs_channel: u16,
    pub cbs_class: CbsChannelClass,
    pub priority: AlertPriority,
    pub received_at_unix: u64,
    pub sent_unix: Option<u64>,
    pub expires_unix: Option<u64>,
    pub acknowledged: bool,
    pub cancelled: bool,
    pub superseded_by: Option<String>,
    pub dedup_key: String,
    pub content_fingerprint: String,
}

impl StoredAlert {
    pub fn is_expired(&self, now_unix: u64) -> bool {
        self.expires_unix
            .map(|exp| now_unix >= exp)
            .unwrap_or(false)
    }

    pub fn is_active(&self, now_unix: u64) -> bool {
        !self.cancelled && self.superseded_by.is_none() && !self.is_expired(now_unix)
    }

    pub fn matches_area_or_district(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        for info in &self.alert.infos {
            for area in &info.areas {
                if area.area_desc.to_ascii_lowercase().contains(&q) {
                    return true;
                }
                for gc in &area.geocodes {
                    if gc.value.to_ascii_lowercase().contains(&q)
                        || format!("{}:{}", gc.value_name, gc.value)
                            .to_ascii_lowercase()
                            .contains(&q)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IngestStatus {
    Accepted,
    Updated,
    Cancelled,
    DuplicateIgnored,
    ExpiredRejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestResult {
    pub status: IngestStatus,
    pub identifier: String,
    pub sender: String,
    pub cbs_channel: u16,
    pub priority: AlertPriority,
    pub affected_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CellBroadcastStore {
    storage_path: Option<PathBuf>,
    alerts: Vec<StoredAlert>,
}

fn build_dedup_key(alert: &CapAlert) -> String {
    format!(
        "{}::{}",
        alert.sender.trim().to_ascii_lowercase(),
        alert.identifier.trim()
    )
}

fn build_content_fingerprint(alert: &CapAlert) -> String {
    let info = alert.primary_info();
    let event = info.map(|i| i.event.trim()).unwrap_or("");
    let headline = info
        .and_then(|i| i.headline.as_deref())
        .unwrap_or("")
        .trim();
    let areas = alert.area_descriptions().join("|");
    format!(
        "{}|{}|{}|{}|{}",
        alert.sender.trim().to_ascii_lowercase(),
        alert.sent.trim(),
        event,
        headline,
        areas
    )
}

fn parse_cap_references(refs: Option<&str>) -> Vec<(Option<String>, String)> {
    let Some(raw) = refs else {
        return Vec::new();
    };
    raw.split_whitespace()
        .filter_map(|token| {
            let parts: Vec<&str> = token.split(',').collect();
            match parts.as_slice() {
                [sender, id, ..] if !id.trim().is_empty() => {
                    Some((Some(sender.trim().to_string()), id.trim().to_string()))
                }
                [id] if !id.trim().is_empty() => Some((None, id.trim().to_string())),
                _ => None,
            }
        })
        .collect()
}

impl CellBroadcastStore {
    pub fn in_memory() -> Self {
        Self {
            storage_path: None,
            alerts: Vec::new(),
        }
    }

    pub fn load(storage_path: PathBuf) -> Self {
        let alerts = fs::read_to_string(&storage_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<StoredAlert>>(&s).ok())
            .unwrap_or_default();
        Self {
            storage_path: Some(storage_path),
            alerts,
        }
    }

    pub fn storage_path(&self) -> Option<&Path> {
        self.storage_path.as_deref()
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = &self.storage_path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(&self.alerts).map_err(|e| e.to_string())?;
        fs::write(&tmp, json).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    pub fn ingest_raw_at(&mut self, raw: &str, now_unix: u64) -> Result<IngestResult, String> {
        let alert = parse_cap_alert(raw)?;
        self.ingest_alert_at(alert, now_unix)
    }

    pub fn ingest_alert_at(
        &mut self,
        alert: CapAlert,
        now_unix: u64,
    ) -> Result<IngestResult, String> {
        let cbs_channel = alert.resolved_cbs_channel();
        let (cbs_class, _) = classify_cbs_channel(cbs_channel);
        let priority = compute_alert_priority(&alert, cbs_channel);
        let dedup_key = build_dedup_key(&alert);
        let content_fingerprint = build_content_fingerprint(&alert);
        let sent_unix = alert.sent_unix();
        let expires_unix = alert.expires_unix();

        // Check duplicate (sender, identifier) or identical active content fingerprint.
        if self.alerts.iter().any(|existing| {
            existing.dedup_key == dedup_key
                || (existing.content_fingerprint == content_fingerprint
                    && existing.is_active(now_unix)
                    && alert.parsed_msg_type() == CapMsgType::Alert)
        }) {
            return Ok(IngestResult {
                status: IngestStatus::DuplicateIgnored,
                identifier: alert.identifier,
                sender: alert.sender,
                cbs_channel,
                priority,
                affected_ids: Vec::new(),
            });
        }

        // Reject already-expired non-Cancel alerts before surfacing.
        if alert.parsed_msg_type() != CapMsgType::Cancel {
            if let Some(exp) = expires_unix {
                if now_unix >= exp {
                    return Ok(IngestResult {
                        status: IngestStatus::ExpiredRejected,
                        identifier: alert.identifier,
                        sender: alert.sender,
                        cbs_channel,
                        priority,
                        affected_ids: Vec::new(),
                    });
                }
            }
        }

        let refs = parse_cap_references(alert.references.as_deref());
        let mut affected_ids = Vec::new();

        match alert.parsed_msg_type() {
            CapMsgType::Cancel => {
                for existing in &mut self.alerts {
                    let matches_ref = refs.iter().any(|(ref_sender, ref_id)| {
                        existing.alert.identifier == *ref_id
                            && ref_sender
                                .as_deref()
                                .map(|s| s.eq_ignore_ascii_case(&existing.alert.sender))
                                .unwrap_or(true)
                    });
                    if matches_ref && !existing.cancelled {
                        existing.cancelled = true;
                        existing.superseded_by = Some(alert.identifier.clone());
                        affected_ids.push(existing.alert.identifier.clone());
                    }
                }
                self.alerts.push(StoredAlert {
                    alert: alert.clone(),
                    cbs_channel,
                    cbs_class,
                    priority,
                    received_at_unix: now_unix,
                    sent_unix,
                    expires_unix,
                    acknowledged: true,
                    cancelled: true,
                    superseded_by: None,
                    dedup_key,
                    content_fingerprint,
                });
                self.save()?;
                Ok(IngestResult {
                    status: IngestStatus::Cancelled,
                    identifier: alert.identifier,
                    sender: alert.sender,
                    cbs_channel,
                    priority,
                    affected_ids,
                })
            }
            CapMsgType::Update => {
                for existing in &mut self.alerts {
                    let matches_ref = refs.iter().any(|(ref_sender, ref_id)| {
                        existing.alert.identifier == *ref_id
                            && ref_sender
                                .as_deref()
                                .map(|s| s.eq_ignore_ascii_case(&existing.alert.sender))
                                .unwrap_or(true)
                    });
                    if matches_ref && existing.superseded_by.is_none() {
                        existing.superseded_by = Some(alert.identifier.clone());
                        affected_ids.push(existing.alert.identifier.clone());
                    }
                }
                self.alerts.push(StoredAlert {
                    alert: alert.clone(),
                    cbs_channel,
                    cbs_class,
                    priority,
                    received_at_unix: now_unix,
                    sent_unix,
                    expires_unix,
                    acknowledged: false,
                    cancelled: false,
                    superseded_by: None,
                    dedup_key,
                    content_fingerprint,
                });
                self.save()?;
                Ok(IngestResult {
                    status: IngestStatus::Updated,
                    identifier: alert.identifier,
                    sender: alert.sender,
                    cbs_channel,
                    priority,
                    affected_ids,
                })
            }
            _ => {
                self.alerts.push(StoredAlert {
                    alert: alert.clone(),
                    cbs_channel,
                    cbs_class,
                    priority,
                    received_at_unix: now_unix,
                    sent_unix,
                    expires_unix,
                    acknowledged: false,
                    cancelled: false,
                    superseded_by: None,
                    dedup_key,
                    content_fingerprint,
                });
                self.save()?;
                Ok(IngestResult {
                    status: IngestStatus::Accepted,
                    identifier: alert.identifier,
                    sender: alert.sender,
                    cbs_channel,
                    priority,
                    affected_ids,
                })
            }
        }
    }

    pub fn active_alerts(&self, now_unix: u64) -> Vec<StoredAlert> {
        let mut active: Vec<StoredAlert> = self
            .alerts
            .iter()
            .filter(|a| a.is_active(now_unix))
            .cloned()
            .collect();
        active.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| b.received_at_unix.cmp(&a.received_at_unix))
        });
        active
    }

    pub fn active_alerts_for_area(&self, query: &str, now_unix: u64) -> Vec<StoredAlert> {
        self.active_alerts(now_unix)
            .into_iter()
            .filter(|a| a.matches_area_or_district(query))
            .collect()
    }

    pub fn all_alerts(&self) -> &[StoredAlert] {
        &self.alerts
    }

    pub fn acknowledge(&mut self, identifier: &str) -> Result<bool, String> {
        let mut updated = false;
        for alert in &mut self.alerts {
            if alert.alert.identifier == identifier && !alert.acknowledged {
                alert.acknowledged = true;
                updated = true;
            }
        }
        if updated {
            self.save()?;
        }
        Ok(updated)
    }

    pub fn prune_expired(&mut self, now_unix: u64) -> Result<usize, String> {
        let before = self.alerts.len();
        self.alerts.retain(|a| a.is_active(now_unix));
        let removed = before - self.alerts.len();
        if removed > 0 {
            self.save()?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NDMA_SACHET_CAP_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<alert xmlns="urn:oasis:names:tc:emergency:cap:1.2">
  <identifier>NDMA-IN-2026-CYCLONE-001</identifier>
  <sender>sachet@ndma.gov.in</sender>
  <sent>2026-12-02T12:00:00+05:30</sent>
  <status>Actual</status>
  <msgType>Alert</msgType>
  <scope>Public</scope>
  <info>
    <language>en-IN</language>
    <category>Met</category>
    <event>Severe Cyclonic Storm Warning</event>
    <urgency>Immediate</urgency>
    <severity>Extreme</severity>
    <certainty>Observed</certainty>
    <effective>2026-12-02T12:00:00+05:30</effective>
    <expires>2026-12-02T18:00:00+05:30</expires>
    <senderName>National Disaster Management Authority (NDMA)</senderName>
    <headline>Red Alert: Cyclone Landfall Expected</headline>
    <description>Move to designated cyclone shelters immediately.</description>
    <instruction>Avoid coastal areas and follow district administration orders.</instruction>
    <parameter>
      <valueName>CBS_CHANNEL</valueName>
      <value>4370</value>
    </parameter>
    <area>
      <areaDesc>Puri District, Odisha</areaDesc>
      <geocode>
        <valueName>LGD</valueName>
        <value>362</value>
      </geocode>
    </area>
  </info>
  <info>
    <language>hi-IN</language>
    <category>Met</category>
    <event>चक्रवात चेतावनी</event>
    <urgency>Immediate</urgency>
    <severity>Extreme</severity>
    <certainty>Observed</certainty>
    <expires>2026-12-02T18:00:00+05:30</expires>
    <headline>रेड अलर्ट: चक्रवात की चेतावनी</headline>
    <area>
      <areaDesc>पुरी जिला, ओडिशा</areaDesc>
    </area>
  </info>
</alert>"#;

    #[test]
    fn parses_iso8601_ist_and_utc_equivalently() {
        let ist = parse_iso8601_to_unix_secs("2026-12-02T12:00:00+05:30").expect("ist");
        let utc = parse_iso8601_to_unix_secs("2026-12-02T06:30:00Z").expect("utc");
        assert_eq!(ist, utc);

        let nyc = parse_iso8601_to_unix_secs("2026-12-02T01:30:00-05:00").expect("nyc");
        assert_eq!(nyc, utc);

        assert!(parse_iso8601_to_unix_secs("2026-02-29T00:00:00Z").is_err());
        assert!(parse_iso8601_to_unix_secs("not-a-timestamp").is_err());
    }

    #[test]
    fn rejects_non_ascii_timestamps_without_panicking() {
        // A multi-byte char at a fixed slice offset used to panic.
        assert!(parse_iso8601_to_unix_secs("2026-12-02T12:00:0é").is_err());
        assert!(parse_iso8601_to_unix_secs("2026-12-02T12:00:00+05:é").is_err());
        assert!(parse_iso8601_to_unix_secs("2026-12-02T12:00:00Zé").is_err());
    }

    #[test]
    fn parses_ndma_sachet_cap_xml_with_multilingual_info_and_geocodes() {
        let alert = parse_cap_alert(NDMA_SACHET_CAP_XML).expect("parse NDMA XML");
        assert_eq!(alert.identifier, "NDMA-IN-2026-CYCLONE-001");
        assert_eq!(alert.sender, "sachet@ndma.gov.in");
        assert_eq!(alert.infos.len(), 2);
        assert_eq!(alert.resolved_cbs_channel(), 4370);
        assert_eq!(alert.severity(), CapSeverity::Extreme);
        assert_eq!(alert.urgency(), CapUrgency::Immediate);

        let primary = alert.primary_info().expect("primary info");
        assert_eq!(primary.language.as_deref(), Some("en-IN"));
        assert_eq!(primary.areas[0].area_desc, "Puri District, Odisha");
        assert_eq!(primary.areas[0].geocodes[0].value_name, "LGD");
        assert_eq!(primary.areas[0].geocodes[0].value, "362");
    }

    #[test]
    fn parses_cap_json_feed_with_aliases() {
        let json = r#"{
            "identifier": "FEMA-US-2026-991",
            "sender": "ipaws@fema.gov",
            "sent": "2026-12-02T07:00:00Z",
            "status": "Actual",
            "msgType": "Alert",
            "info": {
                "language": "en-US",
                "event": "Tornado Warning",
                "urgency": "Immediate",
                "severity": "Severe",
                "certainty": "Observed",
                "expires": "2026-12-02T09:00:00Z",
                "headline": "Take Shelter Now",
                "area": {
                    "areaDesc": "King County, WA"
                }
            }
        }"#;
        let alert = parse_cap_alert(json).expect("parse CAP JSON");
        assert_eq!(alert.identifier, "FEMA-US-2026-991");
        assert_eq!(alert.resolved_cbs_channel(), 4373);
        assert_eq!(alert.area_descriptions(), vec!["King County, WA"]);
    }

    #[test]
    fn store_deduplicates_updates_cancels_expires_and_persists() {
        let sent_ts = parse_iso8601_to_unix_secs("2026-12-02T12:00:00+05:30").unwrap();
        let active_ts = sent_ts + 600;
        let expired_ts = parse_iso8601_to_unix_secs("2026-12-02T18:00:00+05:30").unwrap() + 1;

        let dir =
            std::env::temp_dir().join(format!("onuron_cb_test_{}_{}", std::process::id(), sent_ts));
        let _ = fs::remove_dir_all(&dir);
        let store_path = dir.join("alerts.json");

        let mut store = CellBroadcastStore::load(store_path.clone());

        // 1. Initial ingest
        let r1 = store
            .ingest_raw_at(NDMA_SACHET_CAP_XML, active_ts)
            .expect("ingest");
        assert_eq!(r1.status, IngestStatus::Accepted);
        assert_eq!(r1.cbs_channel, 4370);
        assert_eq!(r1.priority, AlertPriority::CriticalOverride);
        assert_eq!(store.active_alerts(active_ts).len(), 1);
        assert_eq!(store.active_alerts_for_area("Puri", active_ts).len(), 1);
        assert_eq!(store.active_alerts_for_area("LGD:362", active_ts).len(), 1);
        assert_eq!(store.active_alerts_for_area("Mumbai", active_ts).len(), 0);

        // 2. Duplicate delivery must be ignored
        let dup = store
            .ingest_raw_at(NDMA_SACHET_CAP_XML, active_ts + 5)
            .expect("duplicate");
        assert_eq!(dup.status, IngestStatus::DuplicateIgnored);
        assert_eq!(store.active_alerts(active_ts + 5).len(), 1);

        // 3. Persistence across reload
        let mut reloaded = CellBroadcastStore::load(store_path.clone());
        assert_eq!(reloaded.active_alerts(active_ts).len(), 1);
        assert!(reloaded.acknowledge("NDMA-IN-2026-CYCLONE-001").unwrap());
        assert!(reloaded.active_alerts(active_ts)[0].acknowledged);

        // 4. Expiry filtering and stale replay rejection
        assert_eq!(reloaded.active_alerts(expired_ts).len(), 0);
        let stale = reloaded
            .ingest_raw_at(
                NDMA_SACHET_CAP_XML
                    .replace("NDMA-IN-2026-CYCLONE-001", "NDMA-STALE-002")
                    .as_str(),
                expired_ts,
            )
            .expect("stale check");
        assert_eq!(stale.status, IngestStatus::ExpiredRejected);

        // 5. Update and Cancel via <references>
        let update_xml = NDMA_SACHET_CAP_XML
            .replace("NDMA-IN-2026-CYCLONE-001", "NDMA-IN-2026-CYCLONE-002")
            .replace(
                "<msgType>Alert</msgType>",
                "<msgType>Update</msgType><references>sachet@ndma.gov.in,NDMA-IN-2026-CYCLONE-001,2026-12-02T12:00:00+05:30</references>",
            );
        let upd = reloaded.ingest_raw_at(&update_xml, active_ts + 60).unwrap();
        assert_eq!(upd.status, IngestStatus::Updated);
        assert_eq!(upd.affected_ids, vec!["NDMA-IN-2026-CYCLONE-001"]);
        let active_after_update = reloaded.active_alerts(active_ts + 60);
        assert_eq!(active_after_update.len(), 1);
        assert_eq!(
            active_after_update[0].alert.identifier,
            "NDMA-IN-2026-CYCLONE-002"
        );

        let cancel_xml = NDMA_SACHET_CAP_XML
            .replace("NDMA-IN-2026-CYCLONE-001", "NDMA-IN-2026-CYCLONE-003")
            .replace(
                "<msgType>Alert</msgType>",
                "<msgType>Cancel</msgType><references>sachet@ndma.gov.in,NDMA-IN-2026-CYCLONE-002,2026-12-02T12:00:00+05:30</references>",
            );
        let can = reloaded
            .ingest_raw_at(&cancel_xml, active_ts + 120)
            .unwrap();
        assert_eq!(can.status, IngestStatus::Cancelled);
        assert_eq!(can.affected_ids, vec!["NDMA-IN-2026-CYCLONE-002"]);
        assert_eq!(reloaded.active_alerts(active_ts + 120).len(), 0);

        let pruned = reloaded.prune_expired(active_ts + 120).unwrap();
        assert_eq!(pruned, 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_malformed_xml_gracefully() {
        assert!(parse_cap_xml("<alert><identifier>1</identifier></alert>").is_err());
        assert!(parse_cap_xml("<alert><identifier>1</unclosed>").is_err());
        assert!(parse_cap_xml("<notcap/>").is_err());
    }
}
