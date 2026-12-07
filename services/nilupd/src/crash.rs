// services/nilupd/src/crash.rs — named crash points for the power-cut matrix.
//
// An update is only crash-safe if the durable on-disk state at *every* boundary
// still recovers to either the old complete system or the new complete system.
// Unit tests arm one point at a time and let the apply path panic there; the
// unwinding skips the `?`-error cleanup branches, which is much closer to an
// abrupt power loss than returning an `Err` ever could be.
//
// The trigger is compiled only under `#[cfg(test)]`. Release builds still
// contain the same enum and call sites (so there is a single code path to
// review), but `crash_point` is an empty inline function. There is deliberately
// no environment variable, configuration file, or IPC command that can arm a
// crash point in production: a switch that can abort an update is a denial-of-
// service backdoor and must never ship.

/// Named positions in the payload update transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CrashPoint {
    /// The fetched payload is on disk; the installation has not been touched.
    AfterFetch,
    /// The signed manifest verified, before payload files are read or staged.
    AfterManifestSignature,
    /// Part-way through writing one staged file (not yet fsynced).
    MidFileWrite,
    /// One staged file is fully written and fsynced.
    AfterFileFsync,
    /// The whole staged tree and the slot directory are fsynced.
    AfterSlotDirFsync,
    /// The pending journal has been written and fsynced.
    AfterJournalWrite,
    /// The staged tree is complete; immediately before its rename into place.
    BeforeTreeRename,
    /// The tree rename is durable; the active pointer has not moved.
    AfterTreeRename,
    /// The active-slot pointer moved, but the journal is still present.
    AfterActiveFlip,
    /// The journal is gone, the old tree is pruned, the transaction is done.
    AfterJournalCommit,
}

#[cfg(test)]
pub(crate) use armed::{arm as arm_crash_point, hit as crash_point};

/// Test-only power-cut driver: arm via `NILUPD_CRASH_AT=<Point>` and halt at
/// that boundary so the host can SIGKILL QEMU and lose the page cache.
///
/// This is behind the `powercut` feature and is **never** enabled in a release
/// build: a switch that can abort an update in production would be a DoS
/// backdoor. The QEMU harness builds its own throwaway binary with the feature.
#[cfg(all(not(test), feature = "powercut"))]
pub(crate) use powercut::hit as crash_point;

#[cfg(all(not(test), feature = "powercut"))]
mod powercut {
    use super::CrashPoint;
    use std::io::Write;

    pub fn hit(point: CrashPoint) {
        let Ok(want) = std::env::var("NILUPD_CRASH_AT") else {
            return;
        };
        let name = format!("{point:?}");
        if want != name {
            return;
        }
        println!("POWER_CUT {name}");
        let _ = std::io::stdout().flush();
        // Halt with the process alive: the harness kills QEMU, so unsynced
        // writes are actually lost instead of being flushed by a clean exit.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
}

#[cfg(all(not(test), not(feature = "powercut")))]
#[inline(always)]
pub(crate) fn crash_point(_point: CrashPoint) {}

#[cfg(test)]
mod armed {
    use super::CrashPoint;
    use std::cell::Cell;

    thread_local! {
        static POINT: Cell<Option<CrashPoint>> = const { Cell::new(None) };
    }

    /// Arm (or disarm with `None`) the current test thread.
    pub fn arm(point: Option<CrashPoint>) {
        POINT.with(|slot| slot.set(point));
    }

    /// Panic if this thread is armed for `point`.
    ///
    /// The point is disarmed before panicking so a panic hook or a retry in the
    /// same thread cannot trigger it a second time.
    pub fn hit(point: CrashPoint) {
        if POINT.with(|slot| slot.get()) == Some(point) {
            POINT.with(|slot| slot.set(None));
            panic!("nilupd crash injection: {point:?}");
        }
    }
}
