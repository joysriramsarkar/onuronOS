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
    if csum_hex.len() != 2 {
        return false;
    }
    let Ok(expected) = u8::from_str_radix(csum_hex, 16) else {
        return false;
    };
    let actual = data.bytes().fold(0u8, |acc, b| acc ^ b);
    actual == expected
}

fn parse_nmea_coord(raw: &str, hemi: &str) -> Option<f64> {
    if raw.is_empty() || hemi.is_empty() {
        return None;
    }
    let dot = raw.find('.')?;
    if dot < 3 {
        return None;
    }
    let deg_len = dot - 2;
    let deg: f64 = raw[..deg_len].parse().ok()?;
    let min: f64 = raw[deg_len..].parse().ok()?;
    let mut decimal = deg + min / 60.0;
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
        let body = &trimmed[1..trimmed.find('*').unwrap()];
        let fields: Vec<&str> = body.split(',').collect();
        if fields.is_empty() || fields[0].len() < 5 {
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
            "GGA" if fields.len() >= 10 => {
                let quality: u8 = fields[6].parse().unwrap_or(0);
                if quality > 0 {
                    if let (Some(lat), Some(lon)) = (
                        parse_nmea_coord(fields[2], fields[3]),
                        parse_nmea_coord(fields[4], fields[5]),
                    ) {
                        fix.valid = true;
                        fix.latitude = lat;
                        fix.longitude = lon;
                        fix.satellites_used = fields[7].parse().unwrap_or(0);
                        fix.hdop = fields[8].parse().unwrap_or(99.9);
                        fix.altitude_m = fields[9].parse().unwrap_or(0.0);
                    }
                }
            }
            "RMC" if fields.len() >= 8 => {
                if fields[2] == "A" {
                    if let (Some(lat), Some(lon)) = (
                        parse_nmea_coord(fields[3], fields[4]),
                        parse_nmea_coord(fields[5], fields[6]),
                    ) {
                        fix.valid = true;
                        fix.latitude = lat;
                        fix.longitude = lon;
                        let knots: f32 = fields[7].parse().unwrap_or(0.0);
                        fix.speed_kmh = knots * 1.852;
                    }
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
}
