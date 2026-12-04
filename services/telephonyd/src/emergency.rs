// services/telephonyd/src/emergency.rs — Indian ERSS & Global Emergency Number Classifier
//
// Implements 3GPP TS 22.101 / RFC 5031 / Indian DoT & MHA ERSS-112 emergency number
// classification and lockscreen-bypass routing policy without fabricating live modem
// hardware when running on QEMU or simulated host environments.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmergencyRegion {
    IndiaErs,
    Global3gpp,
    NorthAmerica,
    Commonwealth,
    EastAsia,
    Oceania,
    NonEmergency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmergencyCategory {
    UnifiedErs,
    Police,
    Fire,
    MedicalAmbulance,
    DisasterManagement,
    WomenAndChild,
    GeneralEmergency,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmergencyRoutingMode {
    HardwareBaseband,
    SimulatedBaseband,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmergencyClassification {
    pub raw_input: String,
    pub normalized_number: String,
    pub is_emergency: bool,
    pub region: EmergencyRegion,
    pub category: EmergencyCategory,
    pub bypass_lockscreen: bool,
    pub allow_without_sim: bool,
    pub service_urn: String,
    pub display_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmergencyRouteDecision {
    pub allowed: bool,
    pub classification: EmergencyClassification,
    pub lockscreen_active: bool,
    pub lockscreen_bypassed: bool,
    pub sim_ready: bool,
    pub sim_bypassed: bool,
    pub limited_service: bool,
    pub routing_mode: EmergencyRoutingMode,
    pub is_simulated: bool,
    pub at_dial_command: String,
    pub reason: String,
}

struct EmergencySpec {
    number: &'static str,
    region: EmergencyRegion,
    category: EmergencyCategory,
    allow_without_sim: bool,
    service_urn: &'static str,
    display_label: &'static str,
}

const EMERGENCY_TABLE: &[EmergencySpec] = &[
    // India ERSS & 3GPP universal emergency number
    EmergencySpec {
        number: "112",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::UnifiedErs,
        allow_without_sim: true,
        service_urn: "urn:service:sos",
        display_label: "India ERSS 112 / Global 3GPP Emergency",
    },
    // Indian legacy & statutory emergency shortcodes
    EmergencySpec {
        number: "100",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::Police,
        allow_without_sim: true,
        service_urn: "urn:service:sos.police",
        display_label: "India Police (100 -> ERSS 112)",
    },
    EmergencySpec {
        number: "101",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::Fire,
        allow_without_sim: true,
        service_urn: "urn:service:sos.fire",
        display_label: "India Fire & Rescue (101)",
    },
    EmergencySpec {
        number: "102",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::MedicalAmbulance,
        allow_without_sim: true,
        service_urn: "urn:service:sos.ambulance",
        display_label: "India Medical Ambulance (102)",
    },
    EmergencySpec {
        number: "108",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::MedicalAmbulance,
        allow_without_sim: true,
        service_urn: "urn:service:sos.ambulance",
        display_label: "India State EMS & Disaster Ambulance (108)",
    },
    EmergencySpec {
        number: "1070",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::DisasterManagement,
        allow_without_sim: false,
        service_urn: "urn:service:sos.disaster",
        display_label: "India NDMA National Disaster Helpline (1070)",
    },
    EmergencySpec {
        number: "1077",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::DisasterManagement,
        allow_without_sim: false,
        service_urn: "urn:service:sos.disaster",
        display_label: "India District Disaster Control Room (1077)",
    },
    EmergencySpec {
        number: "1078",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::DisasterManagement,
        allow_without_sim: false,
        service_urn: "urn:service:sos.disaster",
        display_label: "India NDRF Disaster Helpline (1078)",
    },
    EmergencySpec {
        number: "1091",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::WomenAndChild,
        allow_without_sim: false,
        service_urn: "urn:service:sos.helpline",
        display_label: "India Women Helpline (1091)",
    },
    EmergencySpec {
        number: "1098",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::WomenAndChild,
        allow_without_sim: false,
        service_urn: "urn:service:sos.helpline",
        display_label: "India Childline Emergency (1098)",
    },
    EmergencySpec {
        number: "181",
        region: EmergencyRegion::IndiaErs,
        category: EmergencyCategory::WomenAndChild,
        allow_without_sim: false,
        service_urn: "urn:service:sos.helpline",
        display_label: "India Women Helpline Universal (181)",
    },
    // Global emergency numbers
    EmergencySpec {
        number: "911",
        region: EmergencyRegion::NorthAmerica,
        category: EmergencyCategory::GeneralEmergency,
        allow_without_sim: true,
        service_urn: "urn:service:sos",
        display_label: "North America / Global 911",
    },
    EmergencySpec {
        number: "999",
        region: EmergencyRegion::Commonwealth,
        category: EmergencyCategory::GeneralEmergency,
        allow_without_sim: true,
        service_urn: "urn:service:sos",
        display_label: "UK / Commonwealth / Bangladesh 999",
    },
    EmergencySpec {
        number: "110",
        region: EmergencyRegion::EastAsia,
        category: EmergencyCategory::Police,
        allow_without_sim: true,
        service_urn: "urn:service:sos.police",
        display_label: "Japan / China / Germany Police 110",
    },
    EmergencySpec {
        number: "119",
        region: EmergencyRegion::EastAsia,
        category: EmergencyCategory::Fire,
        allow_without_sim: true,
        service_urn: "urn:service:sos.fire",
        display_label: "Japan / South Korea / Taiwan Fire & EMS 119",
    },
    EmergencySpec {
        number: "000",
        region: EmergencyRegion::Oceania,
        category: EmergencyCategory::GeneralEmergency,
        allow_without_sim: true,
        service_urn: "urn:service:sos",
        display_label: "Australia Triple Zero (000)",
    },
    EmergencySpec {
        number: "111",
        region: EmergencyRegion::Oceania,
        category: EmergencyCategory::GeneralEmergency,
        allow_without_sim: true,
        service_urn: "urn:service:sos",
        display_label: "New Zealand Emergency (111)",
    },
];

/// Normalize a dial string by stripping whitespace, formatting punctuation, and optional `tel:` URI scheme.
/// Preserves `+`, `*`, `#`, and digits so non-emergency numbers like `+112` or `*112#` are never misclassified.
pub fn normalize_dial_number(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = if trimmed.len() >= 4 && trimmed[..4].eq_ignore_ascii_case("tel:") {
        trimmed[4..].trim()
    } else {
        trimmed
    };

    let mut out = String::with_capacity(without_scheme.len());
    for ch in without_scheme.chars() {
        match ch {
            '0'..='9' | '+' | '*' | '#' => out.push(ch),
            ' ' | '\t' | '\r' | '\n' | '-' | '(' | ')' | '.' => {}
            other => out.push(other),
        }
    }
    out
}

/// Classify a phone number against Indian ERSS and global emergency tables.
pub fn classify_emergency_number(raw: &str) -> EmergencyClassification {
    let normalized = normalize_dial_number(raw);
    if let Some(spec) = EMERGENCY_TABLE.iter().find(|s| s.number == normalized) {
        return EmergencyClassification {
            raw_input: raw.to_string(),
            normalized_number: normalized,
            is_emergency: true,
            region: spec.region,
            category: spec.category,
            bypass_lockscreen: true,
            allow_without_sim: spec.allow_without_sim,
            service_urn: spec.service_urn.to_string(),
            display_label: spec.display_label.to_string(),
        };
    }

    EmergencyClassification {
        raw_input: raw.to_string(),
        normalized_number: normalized,
        is_emergency: false,
        region: EmergencyRegion::NonEmergency,
        category: EmergencyCategory::None,
        bypass_lockscreen: false,
        allow_without_sim: false,
        service_urn: String::new(),
        display_label: "Standard Call".to_string(),
    }
}

/// Validate whether a dial attempt is permitted under lockscreen, SIM, and radio state,
/// and determine the honest routing mode (HardwareBaseband vs SimulatedBaseband).
pub fn validate_emergency_route(
    raw_number: &str,
    lockscreen_active: bool,
    sim_ready: bool,
    radio_state: &str,
    is_hardware: bool,
) -> Result<EmergencyRouteDecision, String> {
    let classification = classify_emergency_number(raw_number);
    if classification.normalized_number.is_empty() {
        return Err("Phone number cannot be empty".to_string());
    }

    let radio_norm = radio_state.trim().to_ascii_lowercase();
    if matches!(
        radio_norm.as_str(),
        "off" | "airplane" | "disabled" | "powered_off"
    ) {
        return Err(format!(
            "Radio state '{}' cannot route calls (turn off airplane mode)",
            radio_state
        ));
    }

    if lockscreen_active && !classification.bypass_lockscreen {
        return Err(format!(
            "Lockscreen active: '{}' is not an emergency number and cannot bypass lockscreen",
            classification.normalized_number
        ));
    }

    if !sim_ready && !classification.allow_without_sim {
        return Err(format!(
            "SIM missing or locked: '{}' requires an active SIM",
            classification.normalized_number
        ));
    }

    let radio_capable = matches!(
        radio_norm.as_str(),
        "ready" | "simulated" | "limited_service" | "limited"
    );
    if !radio_capable {
        return Err(format!(
            "Radio not ready for routing (state: '{}')",
            radio_state
        ));
    }

    let routing_mode = if is_hardware {
        EmergencyRoutingMode::HardwareBaseband
    } else {
        EmergencyRoutingMode::SimulatedBaseband
    };
    let is_simulated = !is_hardware;
    let sim_bypassed = !sim_ready && classification.allow_without_sim;
    let lockscreen_bypassed = lockscreen_active && classification.bypass_lockscreen;
    let at_dial_command = format!("ATD{};", classification.normalized_number);

    let reason = if classification.is_emergency {
        format!(
            "Emergency route approved for {} ({}) via {}{}{}",
            classification.normalized_number,
            classification.service_urn,
            if is_simulated {
                "simulated-baseband (no live modem hardware)"
            } else {
                "hardware-baseband"
            },
            if lockscreen_bypassed {
                " [lockscreen-bypass]"
            } else {
                ""
            },
            if sim_bypassed {
                " [limited-service-no-sim]"
            } else {
                ""
            }
        )
    } else {
        format!(
            "Standard call route approved for {} via {}",
            classification.normalized_number,
            if is_simulated {
                "simulated-baseband"
            } else {
                "hardware-baseband"
            }
        )
    };

    Ok(EmergencyRouteDecision {
        allowed: true,
        classification,
        lockscreen_active,
        lockscreen_bypassed,
        sim_ready,
        sim_bypassed,
        limited_service: sim_bypassed,
        routing_mode,
        is_simulated,
        at_dial_command,
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_indian_erss_and_statutory_numbers() {
        let erss = classify_emergency_number("112");
        assert!(erss.is_emergency);
        assert_eq!(erss.region, EmergencyRegion::IndiaErs);
        assert_eq!(erss.category, EmergencyCategory::UnifiedErs);
        assert!(erss.bypass_lockscreen);
        assert!(erss.allow_without_sim);
        assert_eq!(erss.service_urn, "urn:service:sos");

        for (num, cat, no_sim) in [
            ("100", EmergencyCategory::Police, true),
            ("101", EmergencyCategory::Fire, true),
            ("102", EmergencyCategory::MedicalAmbulance, true),
            ("108", EmergencyCategory::MedicalAmbulance, true),
            ("1070", EmergencyCategory::DisasterManagement, false),
            ("1077", EmergencyCategory::DisasterManagement, false),
            ("1078", EmergencyCategory::DisasterManagement, false),
            ("1091", EmergencyCategory::WomenAndChild, false),
            ("1098", EmergencyCategory::WomenAndChild, false),
            ("181", EmergencyCategory::WomenAndChild, false),
        ] {
            let c = classify_emergency_number(num);
            assert!(c.is_emergency, "expected {} to be emergency", num);
            assert_eq!(c.region, EmergencyRegion::IndiaErs);
            assert_eq!(c.category, cat);
            assert!(c.bypass_lockscreen);
            assert_eq!(c.allow_without_sim, no_sim);
        }
    }

    #[test]
    fn classifies_global_emergency_numbers_and_normalizes_formatting() {
        for (input, expected_norm, expected_region) in [
            ("911", "911", EmergencyRegion::NorthAmerica),
            (" 9-1-1 ", "911", EmergencyRegion::NorthAmerica),
            ("tel:999", "999", EmergencyRegion::Commonwealth),
            ("(110)", "110", EmergencyRegion::EastAsia),
            ("TEL: 112", "112", EmergencyRegion::IndiaErs),
            ("119", "119", EmergencyRegion::EastAsia),
            ("000", "000", EmergencyRegion::Oceania),
            ("111", "111", EmergencyRegion::Oceania),
        ] {
            let c = classify_emergency_number(input);
            assert!(c.is_emergency, "input '{}' should be emergency", input);
            assert_eq!(c.normalized_number, expected_norm);
            assert_eq!(c.region, expected_region);
            assert!(c.bypass_lockscreen);
            assert!(c.allow_without_sim);
        }
    }

    #[test]
    fn does_not_misclassify_non_emergency_or_prefixed_numbers() {
        for non_emg in [
            "+112",
            "1120",
            "9111",
            "*112#",
            "+919876543210",
            "1800112911",
            "",
        ] {
            let c = classify_emergency_number(non_emg);
            assert!(!c.is_emergency, "'{}' must not be emergency", non_emg);
            assert!(!c.bypass_lockscreen);
            assert!(!c.allow_without_sim);
            assert_eq!(c.region, EmergencyRegion::NonEmergency);
        }
    }

    #[test]
    fn lockscreen_bypass_allows_emergency_and_blocks_normal_numbers() {
        // Locked + normal number -> rejected
        let blocked = validate_emergency_route("+919876543210", true, true, "ready", false);
        assert!(blocked.is_err());
        assert!(blocked.unwrap_err().contains("Lockscreen active"));

        // Locked + Indian 112 (simulated baseband) -> allowed with honest simulated flag
        let erss_route = validate_emergency_route("112", true, true, "ready", false)
            .expect("112 bypasses lockscreen");
        assert!(erss_route.allowed);
        assert!(erss_route.lockscreen_bypassed);
        assert!(!erss_route.sim_bypassed);
        assert!(erss_route.is_simulated);
        assert_eq!(
            erss_route.routing_mode,
            EmergencyRoutingMode::SimulatedBaseband
        );
        assert_eq!(erss_route.at_dial_command, "ATD112;");

        // Locked + no SIM + 911/999/110 -> allowed in limited service
        for num in ["112", "911", "999", "110"] {
            let no_sim = validate_emergency_route(num, true, false, "limited_service", false)
                .unwrap_or_else(|e| panic!("{} without SIM failed: {}", num, e));
            assert!(no_sim.lockscreen_bypassed);
            assert!(no_sim.sim_bypassed);
            assert!(no_sim.limited_service);
            assert!(no_sim.is_simulated);
        }

        // Hardware modem flag sets HardwareBaseband and is_simulated = false
        let hw = validate_emergency_route("112", true, false, "ready", true)
            .expect("hardware emergency route");
        assert!(!hw.is_simulated);
        assert_eq!(hw.routing_mode, EmergencyRoutingMode::HardwareBaseband);
    }

    #[test]
    fn airplane_mode_blocks_even_emergency_routing() {
        let err = validate_emergency_route("112", true, true, "airplane", false).unwrap_err();
        assert!(err.contains("airplane"));
    }
}
