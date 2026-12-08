// runtime/nilhal/src/value.rs — Provenance for values reported by NilHAL.
//
// The HAL exists so that callers never have to guess whether a number came
// from hardware, from a simulation, or from nowhere at all. A placeholder is
// never `HalValue::Available`: if a backend cannot read the device it says
// `Unavailable` (or `Simulated` when it is deliberately fabricating a value
// for a simulated environment), and the caller decides what to draw.
//
// This mirrors the `is_simulated` flag that already travels with battery
// telemetry (`HalBatteryInfo` / `BatteryInfoPayload`) and the strict/infallible
// accessor pair in `runtime/nilpower` and `runtime/nilnet`.

use serde::{Deserialize, Serialize};

/// Where a value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Provenance {
    /// Read from real hardware (or a real kernel interface).
    Available,
    /// Deliberately produced by a simulated backend (Fake/QEMU), not hardware.
    Simulated,
    /// The backend has no value: no device, no readable source, or the
    /// operation is not implemented.
    Unavailable,
}

impl Provenance {
    /// True only for real hardware readings.
    pub fn is_available(self) -> bool {
        matches!(self, Provenance::Available)
    }

    /// True only for values the backend itself invented for simulation.
    pub fn is_simulated(self) -> bool {
        matches!(self, Provenance::Simulated)
    }

    /// True when no value exists at all.
    pub fn is_unavailable(self) -> bool {
        matches!(self, Provenance::Unavailable)
    }

    /// Stable lowercase label, suitable for diagnostics and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Provenance::Available => "available",
            Provenance::Simulated => "simulated",
            Provenance::Unavailable => "unavailable",
        }
    }
}

impl std::fmt::Display for Provenance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A value together with its provenance.
///
/// A caller that only needs to draw something may use the infallible trait
/// getters, but it must render the `Simulated`/`Unavailable` state; a caller
/// that is about to claim "the panel is 1080x2400" must require
/// `HalValue::Available`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HalValue<T> {
    /// Read from hardware/kernel state.
    Available(T),
    /// Fabricated by a simulated backend; real in a simulator, not telemetry.
    Simulated(T),
    /// No value.
    #[default]
    Unavailable,
}

impl<T> HalValue<T> {
    /// True only when the value is a real hardware reading.
    pub fn is_available(&self) -> bool {
        matches!(self, HalValue::Available(_))
    }

    /// True when the value is a simulation, not hardware.
    pub fn is_simulated(&self) -> bool {
        matches!(self, HalValue::Simulated(_))
    }

    /// True when the value is absent.
    pub fn is_unavailable(&self) -> bool {
        matches!(self, HalValue::Unavailable)
    }

    /// Provenance without consuming the value.
    pub fn provenance(&self) -> Provenance {
        match self {
            HalValue::Available(_) => Provenance::Available,
            HalValue::Simulated(_) => Provenance::Simulated,
            HalValue::Unavailable => Provenance::Unavailable,
        }
    }

    /// Borrow the contained value, keeping its provenance.
    ///
    /// `clippy::should_implement_trait` fires because the name matches
    /// `AsRef::as_ref`; the enum cannot implement `AsRef` for a meaningful
    /// target, so an inherent method that also returns provenance is the
    /// intended shape.
    #[allow(clippy::should_implement_trait)]
    pub fn as_ref(&self) -> HalValue<&T> {
        match self {
            HalValue::Available(v) => HalValue::Available(v),
            HalValue::Simulated(v) => HalValue::Simulated(v),
            HalValue::Unavailable => HalValue::Unavailable,
        }
    }

    /// The contained value for both `Available` and `Simulated`.
    ///
    /// Callers using this must still consult [`HalValue::provenance`] before
    /// presenting the value as a hardware reading.
    pub fn value(&self) -> Option<&T> {
        match self {
            HalValue::Available(v) | HalValue::Simulated(v) => Some(v),
            HalValue::Unavailable => None,
        }
    }

    /// The value only when it is a real reading.
    pub fn available(&self) -> Option<&T> {
        match self {
            HalValue::Available(v) => Some(v),
            _ => None,
        }
    }

    /// Consume the wrapper, returning the value for a real reading and
    /// `fallback` otherwise (including `Simulated`).
    ///
    /// `fallback` is a display default, never telemetry: do not report its
    /// origin as `Available`.
    pub fn unwrap_or_simulated(self, fallback: T) -> T {
        match self {
            HalValue::Available(v) => v,
            _ => fallback,
        }
    }
}

/// One subsystem's hardware provenance, as reported by a backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capability {
    /// Dotted subsystem key, e.g. `"display.panel"` or `"input.evdev"`.
    pub subsystem: String,
    pub provenance: Provenance,
    /// Human-readable explanation of what was read, simulated, or missing.
    pub detail: String,
}

impl Capability {
    pub fn new(
        subsystem: impl Into<String>,
        provenance: Provenance,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            subsystem: subsystem.into(),
            provenance,
            detail: detail.into(),
        }
    }
}

/// What a backend can actually do, and how honest each answer is.
///
/// This is a snapshot taken from real probes (sysfs reads, device opens) at
/// call time; it is not a marketing table. A subsystem absent from the matrix
/// is not claimed at all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityMatrix {
    /// Human-readable backend name (from `BackendType::to_string`).
    pub backend: String,
    pub entries: Vec<Capability>,
}

impl CapabilityMatrix {
    pub fn new(backend: impl Into<String>) -> Self {
        Self {
            backend: backend.into(),
            entries: Vec::new(),
        }
    }

    /// Append an entry (builder form).
    pub fn with(
        mut self,
        subsystem: impl Into<String>,
        provenance: Provenance,
        detail: impl Into<String>,
    ) -> Self {
        self.entries
            .push(Capability::new(subsystem, provenance, detail));
        self
    }

    /// Provenance recorded for `subsystem`, if the backend mentions it.
    pub fn provenance(&self, subsystem: &str) -> Option<Provenance> {
        self.entries
            .iter()
            .find(|e| e.subsystem == subsystem)
            .map(|e| e.provenance)
    }

    /// True only when the subsystem is explicitly reported as real hardware.
    pub fn is_available(&self, subsystem: &str) -> bool {
        self.provenance(subsystem)
            .map(Provenance::is_available)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hal_value_reports_and_borrows_provenance() {
        let real: HalValue<u8> = HalValue::Available(42);
        assert!(real.is_available());
        assert!(!real.is_simulated());
        assert!(!real.is_unavailable());
        assert_eq!(real.provenance(), Provenance::Available);
        assert_eq!(real.as_ref(), HalValue::Available(&42));
        assert_eq!(real.available(), Some(&42));
        assert_eq!(real.unwrap_or_simulated(7), 42);

        let simulated: HalValue<u8> = HalValue::Simulated(80);
        assert!(!simulated.is_available());
        assert!(simulated.is_simulated());
        assert_eq!(simulated.value(), Some(&80));
        assert_eq!(simulated.available(), None);
        assert_eq!(simulated.unwrap_or_simulated(7), 7);

        let missing: HalValue<u8> = HalValue::Unavailable;
        assert!(missing.is_unavailable());
        assert_eq!(missing.value(), None);
        assert_eq!(missing.unwrap_or_simulated(7), 7);
        assert_eq!(HalValue::<u8>::default(), HalValue::Unavailable);
    }

    #[test]
    fn provenance_labels_are_stable() {
        assert_eq!(Provenance::Available.as_str(), "available");
        assert_eq!(Provenance::Simulated.to_string(), "simulated");
        assert_eq!(format!("{}", Provenance::Unavailable), "unavailable");
    }

    #[test]
    fn capability_matrix_only_calls_explicit_entries_available() {
        let matrix = CapabilityMatrix::new("Test")
            .with("display.panel", Provenance::Available, "1080x2400")
            .with("display.brightness", Provenance::Simulated, "80")
            .with("input.evdev", Provenance::Unavailable, "no device");

        assert!(matrix.is_available("display.panel"));
        assert!(!matrix.is_available("display.brightness"));
        assert!(!matrix.is_available("input.evdev"));
        assert!(!matrix.is_available("camera.v4l2")); // absent is not available
        assert_eq!(
            matrix.provenance("input.evdev"),
            Some(Provenance::Unavailable)
        );
        assert_eq!(matrix.entries.len(), 3);
    }
}
