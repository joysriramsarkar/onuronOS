// runtime/nilhal/src/gnss.rs — NMEA-0183 GNSS & Indian NavIC (IRNSS) Parser
//
// Parses real NMEA sentences (`$GPGGA`, `$GNGGA`, `$GIGGA`, `$GPRMC`, `$GNRMC`,
// `$GIRMC`, and `$G*GSV` satellite-in-view sentences) with XOR checksum verification.
// Recognises Indian NavIC / IRNSS talker ID (`GI`) alongside GPS (`GP`), GLONASS
// (`GL`), Galileo (`GA`), and multi-constellation (`GN`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Constellation {
    Gps,
    NavIC,
    Glonass,
    Galileo,
    MultiGnss,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GnssFix {
    pub valid: bool,
    pub latitude: f64,
    pub longitude: f64,
    pub altitude_m: f32,
    pub speed_kmh: f32,
    pub satellites_used: u8,
    pub hdop: f32,
    pub constellations: Vec<Constellation>,
    pub navic_active: bool,
    pub is_simulated: bool,
}

impl Default for GnssFix {
    fn default() -> Self {
        Self {
            valid: false,
            latitude: 0.0,
            longitude: 0.0,
            altitude_m: 0.0,
            speed_kmh: 0.0,
            satellites_used: 0,
            hdop: 99.9,
            constellations: Vec::new(),
            navic_active: false,
            is_simulated: true,
        }
    }
}

pub fn verify_nmea_checksum(sentence: &str) -> bool {
    let trimmed = sentence.trim();
    let Some(body) = trimmed.strip_prefix('$') else {
        return false;
    };
    let Some((data, csum_hex)) = body.split_once('*') else {
        return false;
    };
    if data.is_empty()
        || data.contains('$')
        || data.contains('*')
        || csum_hex.len() != 2
        || !csum_hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return false;
    }
    let Ok(expected) = u8::from_str_radix(csum_hex, 16) else {
        return false;
    };
    let actual = data.bytes().fold(0u8, |acc, b| acc ^ b);
    actual == expected
}

fn parse_nmea_coord(raw: &str, hemi: &str, is_lat: bool) -> Option<f64> {
    if raw.is_empty() || hemi.is_empty() || !raw.is_ascii() {
        return None;
    }
    let valid_hemi = if is_lat {
        matches!(hemi, "N" | "S")
    } else {
        matches!(hemi, "E" | "W")
    };
    if !valid_hemi {
        return None;
    }
    let (whole, frac) = raw.split_once('.')?;
    if whole.len() < 3
        || whole.len() > 5
        || frac.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let deg_len = whole.len() - 2;
    let deg: f64 = whole[..deg_len].parse().ok()?;
    let min: f64 = raw[deg_len..].parse().ok()?;
    if min >= 60.0 {
        return None;
    }
    let max_deg = if is_lat { 90.0 } else { 180.0 };
    let mut decimal = deg + min / 60.0;
    if !decimal.is_finite() || decimal > max_deg {
        return None;
    }
    if matches!(hemi, "S" | "W") {
        decimal = -decimal;
    }
    Some(decimal)
}

fn talker_constellation(talker: &str) -> Option<Constellation> {
    match talker {
        "GP" => Some(Constellation::Gps),
        "GI" => Some(Constellation::NavIC),
        "GL" => Some(Constellation::Glonass),
        "GA" => Some(Constellation::Galileo),
        "GN" => Some(Constellation::MultiGnss),
        _ => None,
    }
}

/// Parses a batch of NMEA-0183 lines from a GNSS receiver (`/dev/ttyGPS*`, `gpsd`).
/// Sets `is_simulated = false` when real valid NMEA sentences are decoded.
pub fn parse_nmea_stream(lines: &[&str]) -> GnssFix {
    let mut fix = GnssFix {
        is_simulated: false,
        ..GnssFix::default()
    };
    let mut seen = BTreeSet::new();

    for line in lines {
        let trimmed = line.trim();
        if !verify_nmea_checksum(trimmed) {
            continue;
        }
        let Some(star) = trimmed.find('*') else {
            continue;
        };
        let body = &trimmed[1..star];
        let fields: Vec<&str> = body.split(',').collect();
        if fields.is_empty() || !fields[0].is_ascii() || fields[0].len() < 5 {
            continue;
        }
        let talker = &fields[0][..2];
        let msg = &fields[0][2..];
        if let Some(c) = talker_constellation(talker) {
            if c == Constellation::NavIC {
                fix.navic_active = true;
            }
            seen.insert(c);
        }

        match msg {
            "GGA" if fields.len() >= 7 => {
                let quality: u8 = fields[6].parse().unwrap_or(0);
                if quality > 0 {
                    if let (Some(lat), Some(lon)) = (
                        parse_nmea_coord(fields[2], fields[3], true),
                        parse_nmea_coord(fields[4], fields[5], false),
                    ) {
                        fix.valid = true;
                        fix.latitude = lat;
                        fix.longitude = lon;
                        fix.satellites_used =
                            fields.get(7).and_then(|s| s.parse().ok()).unwrap_or(0);
                        fix.hdop = fields
                            .get(8)
                            .and_then(|s| s.parse::<f32>().ok())
                            .filter(|v| v.is_finite() && *v >= 0.0)
                            .unwrap_or(99.9);
                        fix.altitude_m = fields
                            .get(9)
                            .and_then(|s| s.parse::<f32>().ok())
                            .filter(|v| v.is_finite())
                            .unwrap_or(0.0);
                    }
                }
            }
            "RMC" if fields.len() >= 7 && fields[2] == "A" => {
                if let (Some(lat), Some(lon)) = (
                    parse_nmea_coord(fields[3], fields[4], true),
                    parse_nmea_coord(fields[5], fields[6], false),
                ) {
                    fix.valid = true;
                    fix.latitude = lat;
                    fix.longitude = lon;
                    let knots = fields
                        .get(7)
                        .and_then(|s| s.parse::<f32>().ok())
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .unwrap_or(0.0);
                    fix.speed_kmh = knots * 1.852;
                }
            }
            _ => {}
        }
    }

    fix.constellations = seen.into_iter().collect();
    fix
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_checksum(body: &str) -> String {
        let csum = body.bytes().fold(0u8, |acc, b| acc ^ b);
        format!("${body}*{csum:02X}")
    }

    #[test]
    fn parses_navic_and_multi_gnss_nmea_stream() {
        let gga = with_checksum("GNGGA,123519,2234.3560,N,08821.8340,E,1,14,0.8,12.4,M,0.0,M,,");
        let rmc = with_checksum("GNRMC,123519,A,2234.3560,N,08821.8340,E,10.0,084.4,021226,0.0,W");
        let gigsv = with_checksum("GIGSV,1,1,04,01,55,140,42,02,48,210,39");
        let bad = "$GPGGA,bad*00".to_string();

        let fix = parse_nmea_stream(&[&gga, &rmc, &gigsv, &bad]);
        assert!(fix.valid);
        assert!(!fix.is_simulated);
        assert!(fix.navic_active);
        assert_eq!(fix.satellites_used, 14);
        assert!((fix.latitude - 22.5726).abs() < 0.001);
        assert!((fix.longitude - 88.3639).abs() < 0.001);
        assert!((fix.speed_kmh - 18.52).abs() < 0.1);
        assert!(fix.constellations.contains(&Constellation::NavIC));
        assert!(fix.constellations.contains(&Constellation::MultiGnss));
    }

    #[test]
    fn rejects_malformed_and_empty_lat_lon_even_with_active_status() {
        let empty_gga = with_checksum("GPGGA,123519,,,,,1,08,1.0,15.0,M,0.0,M,,");
        let bad_hemi_gga =
            with_checksum("GPGGA,123519,2234.3560,E,08821.8340,N,1,08,1.0,15.0,M,0.0,M,,");
        let out_of_range_rmc =
            with_checksum("GPRMC,123519,A,9500.0000,N,18500.0000,E,5.0,084.4,021226,0.0,W");
        let bad_min_rmc =
            with_checksum("GPRMC,123519,A,2275.0000,S,08821.8340,W,5.0,084.4,021226,0.0,W");
        let signed_coord = with_checksum("GPRMC,123519,A,-2234.3560,N,08821.8340,E,1.0");

        let fix = parse_nmea_stream(&[
            &empty_gga,
            &bad_hemi_gga,
            &out_of_range_rmc,
            &bad_min_rmc,
            &signed_coord,
        ]);
        assert!(!fix.valid);
        assert!(!fix.is_simulated);
        assert_eq!(fix.satellites_used, 0);
        assert_eq!(fix.latitude, 0.0);
        assert_eq!(fix.longitude, 0.0);
    }

    #[test]
    fn handles_partial_satellite_hdop_and_truncated_fields_safely() {
        // Truncated GGA without altitude/HDOP/sats, followed by partial GSV satellite tuples
        let truncated_gga = with_checksum("GIGGA,123519,2836.8340,N,07712.5400,E,1");
        let partial_sats_gga =
            with_checksum("GPGGA,123520,2836.8340,N,07712.5400,E,1,,NaN,bad,M");
        let partial_gsv = with_checksum("GIGSV,1,1,04,01,55");
        let truncated_rmc = with_checksum("GNRMC,123520,A,2836.8340,S,07712.5400,W");

        let fix1 = parse_nmea_stream(&[&truncated_gga, &partial_gsv]);
        assert!(fix1.valid);
        assert!(fix1.navic_active);
        assert_eq!(fix1.satellites_used, 0);
        assert_eq!(fix1.hdop, 99.9);
        assert_eq!(fix1.altitude_m, 0.0);

        let fix2 = parse_nmea_stream(&[&partial_sats_gga, &truncated_rmc]);
        assert!(fix2.valid);
        assert!(fix2.latitude < 0.0);
        assert!(fix2.longitude < 0.0);
        assert_eq!(fix2.satellites_used, 0);
        assert!(fix2.hdop.is_finite());
        assert_eq!(fix2.hdop, 99.9);
        assert_eq!(fix2.altitude_m, 0.0);
        assert_eq!(fix2.speed_kmh, 0.0);
    }

    #[test]
    fn checksum_and_utf8_edge_cases_never_panic() {
        assert!(!verify_nmea_checksum(""));
        assert!(!verify_nmea_checksum("$*00"));
        assert!(!verify_nmea_checksum("$GPGGA,1*+A"));
        assert!(!verify_nmea_checksum("$GPGGA$1*00"));

        let utf8_talker = with_checksum("ééGGA,123519,2234.3560,N,08821.8340,E,1,04,1.0,10.0");
        let fix_talker = parse_nmea_stream(&[&utf8_talker]);
        assert!(!fix_talker.valid);
        assert!(fix_talker.constellations.is_empty());

        let utf8_coord = with_checksum("GPGGA,123519,é234.3560,N,08821.8340,E,1,04,1.0,10.0");
        let fix_coord = parse_nmea_stream(&[&utf8_coord]);
        assert!(!fix_coord.valid);
        assert_eq!(fix_coord.constellations, vec![Constellation::Gps]);
    }
}
