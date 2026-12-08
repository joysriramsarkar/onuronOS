// runtime/nilrt/src/intent.rs — Canonical URI Intent & Deep-Link Router
//
// Parses and validates Indian & global URI schemes (NPCI UPI `upi://pay`,
// `tel:`, `sms:`, `mailto:`, `geo:`, `https://`, and `onuron://service/...`)
// and resolves them deterministically against registered native `.nilax` or
// isolated Android-container handlers without inventing unconfigured backends.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_URI_LEN: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IntentScheme {
    UpiPay,
    Tel,
    Sms,
    Mailto,
    Geo,
    Https,
    OnuronService,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpiPaymentIntent {
    /// Payee Virtual Payment Address (e.g. `merchant@okaxis`)
    pub pa: String,
    /// Payee display name
    pub pn: Option<String>,
    /// Amount in decimal string (e.g. `499.00`)
    pub am: Option<String>,
    /// ISO 4217 currency code (defaults to `INR`)
    pub cu: String,
    /// Transaction note
    pub tn: Option<String>,
    /// Transaction reference ID
    pub tr: Option<String>,
    /// Merchant Category Code (4 digits)
    pub mc: Option<String>,
}

impl UpiPaymentIntent {
    /// Rebuilds a canonical percent-encoded `upi://pay?...` URI.
    pub fn to_canonical_uri(&self) -> String {
        let mut params = Vec::new();
        params.push(format!("pa={}", percent_encode(&self.pa)));
        if let Some(ref pn) = self.pn {
            params.push(format!("pn={}", percent_encode(pn)));
        }
        if let Some(ref am) = self.am {
            params.push(format!("am={}", percent_encode(am)));
        }
        params.push(format!("cu={}", percent_encode(&self.cu)));
        if let Some(ref tn) = self.tn {
            params.push(format!("tn={}", percent_encode(tn)));
        }
        if let Some(ref tr) = self.tr {
            params.push(format!("tr={}", percent_encode(tr)));
        }
        if let Some(ref mc) = self.mc {
            params.push(format!("mc={}", percent_encode(mc)));
        }
        format!("upi://pay?{}", params.join("&"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedIntent {
    pub scheme: IntentScheme,
    pub raw_uri: String,
    pub target: String,
    pub params: BTreeMap<String, String>,
    pub upi: Option<UpiPaymentIntent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandlerKind {
    NativeApp { app_id: String },
    AtomicService { service_id: String },
    AndroidContainer { pkg_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentHandler {
    pub scheme: IntentScheme,
    pub label: String,
    pub kind: HandlerKind,
    pub requires_network: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IntentDispatchResult {
    Routed {
        intent: ParsedIntent,
        handler: IntentHandler,
    },
    NoHandler {
        intent: ParsedIntent,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentError {
    EmptyUri,
    UriTooLong,
    ControlCharacters,
    UnsupportedScheme(String),
    MalformedUpi(String),
    MalformedTarget(String),
}

impl std::fmt::Display for IntentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IntentError::EmptyUri => write!(f, "URI cannot be empty"),
            IntentError::UriTooLong => write!(f, "URI exceeds {} byte limit", MAX_URI_LEN),
            IntentError::ControlCharacters => write!(f, "URI contains invalid control characters"),
            IntentError::UnsupportedScheme(s) => write!(f, "Unsupported URI scheme: {}", s),
            IntentError::MalformedUpi(s) => write!(f, "Malformed UPI intent: {}", s),
            IntentError::MalformedTarget(s) => write!(f, "Malformed URI target: {}", s),
        }
    }
}

impl std::error::Error for IntentError {}

fn percent_decode(input: &str) -> Result<String, IntentError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = &input[i + 1..i + 3];
                let val = u8::from_str_radix(hex, 16)
                    .map_err(|_| IntentError::MalformedTarget("invalid percent-encoding".into()))?;
                out.push(val);
                i += 3;
            }
            b'%' => {
                return Err(IntentError::MalformedTarget(
                    "truncated percent-encoding".into(),
                ))
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| IntentError::MalformedTarget("non-UTF8 URI escape".into()))
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'@') {
            out.push(b as char);
        } else if b == b' ' {
            out.push_str("%20");
        } else {
            out.push('%');
            out.push_str(&format!("{:02X}", b));
        }
    }
    out
}

fn parse_query_map(query: &str) -> Result<BTreeMap<String, String>, IntentError> {
    let mut map = BTreeMap::new();
    if query.is_empty() {
        return Ok(map);
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (percent_decode(k)?, percent_decode(v)?),
            None => (percent_decode(pair)?, String::new()),
        };
        if !k.is_empty() {
            map.insert(k.to_ascii_lowercase(), v);
        }
    }
    Ok(map)
}

pub fn is_valid_upi_vpa(vpa: &str) -> bool {
    let Some((user, psp)) = vpa.split_once('@') else {
        return false;
    };
    if user.is_empty() || psp.is_empty() || psp.contains('@') {
        return false;
    }
    let valid_user = user
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    let valid_psp = psp
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    valid_user && valid_psp && user.len() <= 64 && psp.len() <= 64
}

fn validate_upi_amount(raw: &str) -> Result<String, IntentError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IntentError::MalformedUpi("empty amount".into()));
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() > 2 || parts[0].is_empty() || !parts[0].bytes().all(|b| b.is_ascii_digit()) {
        return Err(IntentError::MalformedUpi("invalid amount format".into()));
    }
    if parts.len() == 2
        && (parts[1].is_empty()
            || parts[1].len() > 2
            || !parts[1].bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(IntentError::MalformedUpi(
            "amount must have at most 2 decimals".into(),
        ));
    }
    let parsed: f64 = trimmed
        .parse()
        .map_err(|_| IntentError::MalformedUpi("unparseable amount".into()))?;
    if !parsed.is_finite() || parsed <= 0.0 || parsed > 100_000.0 {
        return Err(IntentError::MalformedUpi(
            "amount must be > 0 and <= 100000.00".into(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Parses and validates an intent URI across Indian and global OS schemes.
pub fn parse_intent_uri(raw: &str) -> Result<ParsedIntent, IntentError> {
    let uri = raw.trim();
    if uri.is_empty() {
        return Err(IntentError::EmptyUri);
    }
    if uri.len() > MAX_URI_LEN {
        return Err(IntentError::UriTooLong);
    }
    if uri.chars().any(|c| c.is_control()) {
        return Err(IntentError::ControlCharacters);
    }

    let lower = uri.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("upi://") {
        let orig_rest = &uri[6..];
        let (action, query) = orig_rest.split_once('?').unwrap_or((orig_rest, ""));
        if !action.eq_ignore_ascii_case("pay") {
            return Err(IntentError::MalformedUpi(format!(
                "unsupported UPI action '{}'",
                action
            )));
        }
        let _ = rest;
        let params = parse_query_map(query)?;
        let pa = params
            .get("pa")
            .cloned()
            .ok_or_else(|| IntentError::MalformedUpi("missing payee VPA (pa)".into()))?;
        if !is_valid_upi_vpa(&pa) {
            return Err(IntentError::MalformedUpi("invalid VPA format".into()));
        }
        let am = match params.get("am") {
            Some(a) if !a.is_empty() => Some(validate_upi_amount(a)?),
            _ => None,
        };
        let cu = params
            .get("cu")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| "INR".to_string())
            .to_ascii_uppercase();
        if cu.len() != 3 || !cu.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(IntentError::MalformedUpi("invalid currency code".into()));
        }
        let mc = match params.get("mc") {
            Some(m) if !m.is_empty() => {
                if m.len() != 4 || !m.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(IntentError::MalformedUpi("mc must be 4 digits".into()));
                }
                Some(m.clone())
            }
            _ => None,
        };
        let upi = UpiPaymentIntent {
            pa: pa.clone(),
            pn: params.get("pn").filter(|s| !s.is_empty()).cloned(),
            am,
            cu,
            tn: params.get("tn").filter(|s| !s.is_empty()).cloned(),
            tr: params.get("tr").filter(|s| !s.is_empty()).cloned(),
            mc,
        };
        return Ok(ParsedIntent {
            scheme: IntentScheme::UpiPay,
            raw_uri: uri.to_string(),
            target: pa,
            params,
            upi: Some(upi),
        });
    }

    if lower.starts_with("onuron://") {
        let orig_rest = &uri[9..];
        let (path, query) = orig_rest.split_once('?').unwrap_or((orig_rest, ""));
        if path.trim().is_empty() {
            return Err(IntentError::MalformedTarget(
                "empty onuron:// service path".into(),
            ));
        }
        let params = parse_query_map(query)?;
        return Ok(ParsedIntent {
            scheme: IntentScheme::OnuronService,
            raw_uri: uri.to_string(),
            target: path.trim_matches('/').to_string(),
            params,
            upi: None,
        });
    }

    if lower.starts_with("https://") {
        let rest = &uri[8..];
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if host.is_empty() || !host.contains('.') && !host.eq_ignore_ascii_case("localhost") {
            return Err(IntentError::MalformedTarget("invalid https host".into()));
        }
        return Ok(ParsedIntent {
            scheme: IntentScheme::Https,
            raw_uri: uri.to_string(),
            target: host.to_string(),
            params: BTreeMap::new(),
            upi: None,
        });
    }

    if lower.starts_with("tel:") {
        let num = uri[4..].trim();
        if num.is_empty()
            || !num
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b' ' | b'*' | b'#'))
        {
            return Err(IntentError::MalformedTarget("invalid phone number".into()));
        }
        return Ok(ParsedIntent {
            scheme: IntentScheme::Tel,
            raw_uri: uri.to_string(),
            target: num.to_string(),
            params: BTreeMap::new(),
            upi: None,
        });
    }

    if lower.starts_with("sms:") {
        let rest = &uri[4..];
        let (num, query) = rest.split_once('?').unwrap_or((rest, ""));
        if num.trim().is_empty() {
            return Err(IntentError::MalformedTarget("missing sms recipient".into()));
        }
        return Ok(ParsedIntent {
            scheme: IntentScheme::Sms,
            raw_uri: uri.to_string(),
            target: num.trim().to_string(),
            params: parse_query_map(query)?,
            upi: None,
        });
    }

    if lower.starts_with("mailto:") {
        let rest = &uri[7..];
        let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
        if !addr.contains('@') || addr.starts_with('@') || addr.ends_with('@') {
            return Err(IntentError::MalformedTarget("invalid email address".into()));
        }
        return Ok(ParsedIntent {
            scheme: IntentScheme::Mailto,
            raw_uri: uri.to_string(),
            target: addr.trim().to_string(),
            params: parse_query_map(query)?,
            upi: None,
        });
    }

    if lower.starts_with("geo:") {
        let rest = &uri[4..];
        let (coords, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (lat_s, lon_s) = coords
            .split_once(',')
            .ok_or_else(|| IntentError::MalformedTarget("geo: requires lat,lon".into()))?;
        let lat: f64 = lat_s
            .trim()
            .parse()
            .map_err(|_| IntentError::MalformedTarget("invalid latitude".into()))?;
        let lon: f64 = lon_s
            .trim()
            .parse()
            .map_err(|_| IntentError::MalformedTarget("invalid longitude".into()))?;
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return Err(IntentError::MalformedTarget(
                "coordinates out of range".into(),
            ));
        }
        return Ok(ParsedIntent {
            scheme: IntentScheme::Geo,
            raw_uri: uri.to_string(),
            target: format!("{:.6},{:.6}", lat, lon),
            params: parse_query_map(query)?,
            upi: None,
        });
    }

    let scheme_name = uri.split(':').next().unwrap_or(uri).to_string();
    Err(IntentError::UnsupportedScheme(scheme_name))
}

#[derive(Debug, Default)]
pub struct IntentRouter {
    handlers: Vec<IntentHandler>,
}

impl IntentRouter {
    /// Builds a router populated with OnuronOS's built-in native handlers.
    /// Notice: `UpiPay` has no pre-installed PSP bank app by default until a
    /// signed `.nilax` or Android-container UPI PSP handler is registered.
    pub fn with_native_defaults() -> Self {
        let mut r = Self::default();
        r.register(IntentHandler {
            scheme: IntentScheme::Tel,
            label: "ফোন ও ডায়ালার".into(),
            kind: HandlerKind::NativeApp {
                app_id: "phone".into(),
            },
            requires_network: false,
        });
        r.register(IntentHandler {
            scheme: IntentScheme::Sms,
            label: "বার্তা".into(),
            kind: HandlerKind::NativeApp {
                app_id: "messages".into(),
            },
            requires_network: false,
        });
        r.register(IntentHandler {
            scheme: IntentScheme::Https,
            label: "ব্রাউজার".into(),
            kind: HandlerKind::NativeApp {
                app_id: "browser".into(),
            },
            requires_network: true,
        });
        r.register(IntentHandler {
            scheme: IntentScheme::OnuronService,
            label: "সেবা কেন্দ্র (Atomic Service)".into(),
            kind: HandlerKind::AtomicService {
                service_id: "services_hub".into(),
            },
            requires_network: false,
        });
        r
    }

    pub fn register(&mut self, handler: IntentHandler) {
        self.handlers.push(handler);
    }

    pub fn dispatch(&self, uri: &str) -> Result<IntentDispatchResult, IntentError> {
        let intent = parse_intent_uri(uri)?;
        if let Some(handler) = self.handlers.iter().find(|h| h.scheme == intent.scheme) {
            Ok(IntentDispatchResult::Routed {
                intent,
                handler: handler.clone(),
            })
        } else {
            let reason = match intent.scheme {
                IntentScheme::UpiPay => {
                    "No verified UPI PSP app (.nilax or Android container) registered".to_string()
                }
                _ => "No handler registered for scheme".to_string(),
            };
            Ok(IntentDispatchResult::NoHandler { intent, reason })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_npci_upi_intent_and_roundtrips() {
        let uri = "upi://pay?pa=onuron.tea@okicici&pn=Onuron%20Tea%20Stall&am=125.50&cu=inr&tn=Chai%20Order&mc=5814";
        let parsed = parse_intent_uri(uri).expect("valid UPI URI");
        assert_eq!(parsed.scheme, IntentScheme::UpiPay);
        let upi = parsed.upi.expect("upi struct");
        assert_eq!(upi.pa, "onuron.tea@okicici");
        assert_eq!(upi.pn.as_deref(), Some("Onuron Tea Stall"));
        assert_eq!(upi.am.as_deref(), Some("125.50"));
        assert_eq!(upi.cu, "INR");
        assert_eq!(upi.mc.as_deref(), Some("5814"));

        let canonical = upi.to_canonical_uri();
        let reparsed = parse_intent_uri(&canonical).expect("canonical roundtrip");
        assert_eq!(reparsed.upi, Some(upi));
    }

    #[test]
    fn rejects_malformed_upi_intents() {
        assert!(parse_intent_uri("upi://pay?pn=NoVpa").is_err());
        assert!(parse_intent_uri("upi://pay?pa=bad_vpa&am=10").is_err());
        assert!(parse_intent_uri("upi://pay?pa=user@okhdfc&am=0").is_err());
        assert!(parse_intent_uri("upi://pay?pa=user@okhdfc&am=-50").is_err());
        assert!(parse_intent_uri("upi://pay?pa=user@okhdfc&am=10.999").is_err());
        assert!(parse_intent_uri("upi://collect?pa=user@okhdfc").is_err());
    }

    #[test]
    fn dispatches_indian_and_global_schemes_honestly() {
        let mut router = IntentRouter::with_native_defaults();

        match router.dispatch("tel:112").unwrap() {
            IntentDispatchResult::Routed { handler, intent } => {
                assert_eq!(intent.target, "112");
                assert_eq!(
                    handler.kind,
                    HandlerKind::NativeApp {
                        app_id: "phone".into()
                    }
                );
            }
            _ => panic!("tel:112 should route to native phone"),
        }

        // Without a PSP app, UPI fails closed as NoHandler rather than faking payment
        match router
            .dispatch("upi://pay?pa=bharat@upi&am=50.00&cu=INR")
            .unwrap()
        {
            IntentDispatchResult::NoHandler { reason, .. } => {
                assert!(reason.contains("UPI"));
            }
            _ => panic!("UPI without PSP must return NoHandler"),
        }

        // Registering an Android-sandboxed or native PSP routes cleanly
        router.register(IntentHandler {
            scheme: IntentScheme::UpiPay,
            label: "BHIM UPI".into(),
            kind: HandlerKind::AndroidContainer {
                pkg_id: "in.org.npci.upiapp".into(),
            },
            requires_network: true,
        });
        assert!(matches!(
            router.dispatch("upi://pay?pa=bharat@upi&am=50.00").unwrap(),
            IntentDispatchResult::Routed { .. }
        ));

        let geo = parse_intent_uri("geo:22.5726,88.3639?q=Kolkata").unwrap();
        assert_eq!(geo.scheme, IntentScheme::Geo);
        assert_eq!(geo.target, "22.572600,88.363900");
    }
}
