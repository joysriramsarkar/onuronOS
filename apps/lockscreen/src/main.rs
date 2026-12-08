// apps/lockscreen/src/main.rs — OnuronOS PIN & Swipe-to-Unlock Lockscreen
// Uses the official OnuronOS Design System (dark/light themes)
use nilshell::pin::{self, BackoffState};
use nilui::design::{DesignSystem, Palette};
use nilui::{App, Element, Ev};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LockscreenState {
    pub entered_pin: String,
    #[serde(skip)]
    pub pin_record: String,
    pub unlocked: bool,
    /// Mirrors `backoff.failed_attempts` for display and snapshots.
    pub failed_attempts: u32,
    pub drag_offset_y: i32,
    pub status: String,
    /// Persistent failed-attempt state (survives a process restart). Not part
    /// of the UI snapshot: it is owned by the state file.
    #[serde(skip)]
    pub backoff: BackoffState,
    /// Where `backoff` is persisted; a field so tests use a private path.
    #[serde(skip)]
    pub backoff_path: String,
}

const PIN_FILE: &str = "/data/nilos/pin_hash";

/// Failures the UI may report. A fail-safe state has no recorded failure time
/// (the file was missing/corrupt), so it must not be shown as "3 failed
/// attempts" on a device nobody has tried to unlock.
fn displayed_failures(backoff: &BackoffState) -> u32 {
    if backoff.last_failure_unix > 0 {
        backoff.failed_attempts
    } else {
        0
    }
}

impl Default for LockscreenState {
    fn default() -> Self {
        // Load the stored PIN record from disk (never from a hardcoded value).
        // If the file is missing/unreadable, verification always fails — there
        // is no default PIN.
        let pin_record = std::fs::read_to_string(PIN_FILE).unwrap_or_default();
        let backoff = pin::load_backoff(pin::BACKOFF_FILE);
        Self {
            entered_pin: String::new(),
            pin_record,
            unlocked: false,
            failed_attempts: displayed_failures(&backoff),
            drag_offset_y: 0,
            status: "Locked".to_string(),
            backoff,
            backoff_path: pin::BACKOFF_FILE.to_string(),
        }
    }
}

pub fn update(state: &mut LockscreenState, ev: Ev) {
    match ev {
        Ev::Click(d) if d <= 9 => {
            if state.entered_pin.len() < 8 {
                state
                    .entered_pin
                    .push(char::from_digit(d, 10).unwrap_or('0'));
            }
        }
        Ev::Click(10) => {
            state.entered_pin.pop();
        }
        Ev::Click(11) => {
            let now = pin::now_unix();
            // The wait is derived from the persisted state, so restarting the
            // lock screen (or the whole shell) does not clear it.
            let remaining = pin::backoff_remaining(&state.backoff, now);
            if !remaining.is_zero() {
                let secs = remaining.as_secs() + 1;
                state.status = format!("Too many attempts — try again in {secs}s");
                state.entered_pin.clear();
                return;
            }
            // Verify against the stored PIN record (shell::pin). No plaintext
            // compare; the policy and the Argon2id parameters live there.
            let result = pin::check_pin(&state.pin_record, &state.entered_pin);
            if result != pin::CheckResult::Rejected {
                if result == pin::CheckResult::VerifiedNeedsMigration {
                    // Legacy plaintext, v1 SHA-256, or non-default Argon2id
                    // parameters: rewrite the file now that we hold the PIN.
                    match pin::create_record(&state.entered_pin) {
                        Ok(record) => match pin::write_pin_file(PIN_FILE, &record) {
                            Ok(()) => state.pin_record = record,
                            Err(e) => eprintln!(
                                "[lockscreen] WARNING: unlocked, but the legacy PIN record \
                                 could not be upgraded in place: {e}"
                            ),
                        },
                        Err(e) => eprintln!(
                            "[lockscreen] WARNING: unlocked, but this PIN cannot be re-hashed \
                             under the current policy: {e}"
                        ),
                    }
                }
                state.unlocked = true;
                // A correct PIN clears the brake; persist the reset so the
                // next process does not inherit stale failures.
                state.backoff = BackoffState::cleared();
                state.failed_attempts = 0;
                if let Err(e) = pin::save_backoff(&state.backoff_path, &state.backoff) {
                    eprintln!(
                        "[lockscreen] WARNING: unlocked, but the backoff reset was not \
                         persisted: {e}"
                    );
                }
                state.entered_pin.clear();
                let _ = nilui::send_shell_cmd("UNLOCK");
            } else {
                state.unlocked = false;
                state.backoff.record_failure(now);
                state.failed_attempts = displayed_failures(&state.backoff);
                if let Err(e) = pin::save_backoff(&state.backoff_path, &state.backoff) {
                    // Still enforced in this process; a restart would lose it,
                    // so say so instead of pretending it was persisted.
                    eprintln!("[lockscreen] WARNING: failed-attempt count was not persisted: {e}");
                }
                state.entered_pin.clear();
            }
        }
        Ev::Drag(dy) => {
            state.drag_offset_y = dy;
        }
        _ => {}
    }
}

fn view_pin_row(start_num: u32) -> Element {
    Element::Row {
        children: vec![
            Element::Button {
                label: format!("  {}  ", start_num),
                on_click_id: start_num,
            },
            Element::Button {
                label: format!("  {}  ", start_num + 1),
                on_click_id: start_num + 1,
            },
            Element::Button {
                label: format!("  {}  ", start_num + 2),
                on_click_id: start_num + 2,
            },
        ],
    }
}

pub fn view(state: &LockscreenState) -> Element {
    let _ds = DesignSystem::new();
    let _palette = Palette::dark();

    let masked = "*".repeat(state.entered_pin.len());
    let left = pin::backoff_remaining(&state.backoff, pin::now_unix());
    let waiting = if left.is_zero() { None } else { Some(left) };
    let status = if state.unlocked {
        "Unlocked".to_string()
    } else if let Some(left) = waiting {
        format!("Too many attempts — try again in {}s", left.as_secs() + 1)
    } else if state.failed_attempts > 0 {
        format!("Wrong PIN ({} failed attempt(s))", state.failed_attempts)
    } else {
        "Locked — Enter PIN".to_string()
    };

    Element::Column {
        children: vec![
            Element::Text {
                content: "OnuronOS Lockscreen".into(),
            },
            Element::Text { content: status },
            Element::Text {
                content: format!("PIN: [{}]", masked),
            },
            view_pin_row(1),
            view_pin_row(4),
            view_pin_row(7),
            Element::Row {
                children: vec![
                    Element::Button {
                        label: "Clear".into(),
                        on_click_id: 10,
                    },
                    Element::Button {
                        label: "0".into(),
                        on_click_id: 0,
                    },
                    Element::Button {
                        label: "Unlock".into(),
                        on_click_id: 11,
                    },
                ],
            },
        ],
    }
}

fn main() {
    let app = App {
        state: LockscreenState::default(),
        update,
        view,
        on_snapshot: Some(|s| serde_json::to_vec(s).unwrap_or_default()),
        on_restore: Some(|s, bytes| {
            if let Ok(restored) = serde_json::from_slice::<LockscreenState>(bytes) {
                let record = s.pin_record.clone();
                let backoff_path = s.backoff_path.clone();
                *s = restored;
                s.pin_record = record;
                if s.pin_record.is_empty() {
                    s.pin_record = std::fs::read_to_string(PIN_FILE).unwrap_or_default();
                }
                // The brake is owned by the state file, not the snapshot.
                s.backoff_path = backoff_path;
                s.backoff = pin::load_backoff(&s.backoff_path);
                s.failed_attempts = displayed_failures(&s.backoff);
            }
        }),
    };
    app.run("OnuronOS Lockscreen");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state whose brake file is private to the test, so a test never reads
    /// or writes the device's real `/data/nilos/pin_backoff.json`.
    fn test_state(record: String, backoff_path: &str) -> LockscreenState {
        LockscreenState {
            entered_pin: String::new(),
            pin_record: record,
            unlocked: false,
            failed_attempts: 0,
            drag_offset_y: 0,
            status: "Locked".to_string(),
            backoff: BackoffState::cleared(),
            backoff_path: backoff_path.to_string(),
        }
    }

    fn temp_backoff_path(name: &str) -> String {
        let dir =
            std::env::temp_dir().join(format!("onuron-lockscreen-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("pin_backoff.json").to_string_lossy().into_owned()
    }

    fn cleanup(path: &str) {
        if let Some(parent) = std::path::Path::new(path).parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }

    fn type_pin(state: &mut LockscreenState, pin: &str) {
        for ch in pin.chars() {
            update(state, Ev::Click(ch.to_digit(10).unwrap()));
        }
        update(state, Ev::Click(11));
    }

    #[test]
    fn pin_unlock_and_rejection() {
        let backoff = temp_backoff_path("basic");
        let record = pin::create_record("1234").unwrap();
        let mut st = test_state(record, &backoff);

        type_pin(&mut st, "99");
        assert!(!st.unlocked);
        assert_eq!(st.failed_attempts, 1);

        type_pin(&mut st, "1234");
        assert!(st.unlocked);
        assert_eq!(st.failed_attempts, 0);
        cleanup(&backoff);
    }

    #[test]
    fn failed_attempts_survive_a_restart_and_are_still_enforced() {
        let backoff = temp_backoff_path("restart");
        let record = pin::create_record("1234").unwrap();
        let mut st = test_state(record.clone(), &backoff);

        type_pin(&mut st, "0000");
        type_pin(&mut st, "0000");
        type_pin(&mut st, "0000");
        assert_eq!(st.failed_attempts, 3);

        // Simulated process restart: a fresh state reads the file, not zero.
        let restored = pin::load_backoff(&backoff);
        let mut restarted = test_state(record, &backoff);
        restarted.backoff = restored;
        restarted.failed_attempts = restored.failed_attempts;
        assert_eq!(restarted.failed_attempts, 3, "restart must not clear it");

        // The 30 s brake is still active: an attempt now is refused and the
        // counter does not move.
        type_pin(&mut restarted, "1234");
        assert!(!restarted.unlocked, "a restart must not unlock the device");
        assert_eq!(restarted.failed_attempts, 3);
        assert!(
            restarted.status.starts_with("Too many attempts"),
            "unexpected status: {}",
            restarted.status
        );

        // Once the delay has passed the correct PIN unlocks. Rewind the
        // recorded failure instead of sleeping.
        restarted.backoff.last_failure_unix -= 3600;
        type_pin(&mut restarted, "1234");
        assert!(restarted.unlocked);
        assert_eq!(restarted.failed_attempts, 0);
        assert_eq!(pin::load_backoff(&backoff).failed_attempts, 0);
        cleanup(&backoff);
    }

    #[test]
    fn a_successful_unlock_resets_the_persisted_counter() {
        let backoff = temp_backoff_path("reset");
        let record = pin::create_record("1234").unwrap();
        let mut st = test_state(record, &backoff);

        type_pin(&mut st, "0000");
        type_pin(&mut st, "0000");
        assert_eq!(pin::load_backoff(&backoff).failed_attempts, 2);

        type_pin(&mut st, "1234");
        assert!(st.unlocked);
        let persisted = pin::load_backoff(&backoff);
        assert_eq!(persisted.failed_attempts, 0);
        assert_eq!(pin::backoff_remaining(&persisted, pin::now_unix()), {
            std::time::Duration::ZERO
        });
        cleanup(&backoff);
    }

    #[test]
    fn a_corrupt_state_file_fails_safe_but_does_not_brick_the_lockscreen() {
        let backoff = temp_backoff_path("corrupt");
        std::fs::write(&backoff, b"{\"failed_attempts\":").unwrap();

        let record = pin::create_record("1234").unwrap();
        let loaded = pin::load_backoff(&backoff);
        assert!(
            loaded.failed_attempts > 0,
            "a corrupt file must not read as zero failures"
        );
        // ...but it has no recorded failure, so the UI must not claim attempts.
        assert_eq!(displayed_failures(&loaded), 0);
        let mut st = test_state(record, &backoff);
        st.backoff = loaded;
        st.failed_attempts = loaded.failed_attempts;

        // Not bricked: no recorded failure time, so the device is usable now.
        type_pin(&mut st, "1234");
        assert!(st.unlocked);
        cleanup(&backoff);
    }

    #[test]
    fn a_wrong_pin_after_a_corrupt_state_file_is_expensive() {
        let backoff = temp_backoff_path("corrupt-fail");
        std::fs::write(&backoff, b"garbage").unwrap();

        let record = pin::create_record("1234").unwrap();
        let mut st = test_state(record, &backoff);
        let loaded = pin::load_backoff(&backoff);
        st.backoff = loaded;
        st.failed_attempts = loaded.failed_attempts;

        type_pin(&mut st, "0000");
        // Fail-safe (3) + this failure = 5 min, not a free reset.
        assert_eq!(
            pin::retry_delay(st.failed_attempts),
            std::time::Duration::from_secs(5 * 60)
        );
        assert_eq!(
            pin::load_backoff(&backoff).failed_attempts,
            st.failed_attempts
        );
        cleanup(&backoff);
    }
}
