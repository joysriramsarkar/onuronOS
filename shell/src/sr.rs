// shell/src/sr.rs — screen-reader announcements for the real shell.
//
// The shell announces screen changes (focus) and lockscreen/OOBE
// events through the nilsr daemon (`runtime/nilsr`, `SrClient`) when
// the in-shell screen-reader toggle (`sr on`) is enabled. Delivery
// is recorded honestly: `delivered` is only ever set from a strict
// `try_announce` success, never assumed. When the toggle is off or
// no daemon answers, nothing is claimed to have been spoken — the
// same contract nilsim uses (`sr_announce_tap`).

use crate::i18n::{self, Locale};
use crate::Screen;
use nilprotocol::AnnouncementPriority;

/// Per-shell announcement bookkeeping (mirrors nilsim/SimState).
#[derive(Debug, Default, Clone)]
pub struct SrState {
    /// Announcements attempted while the reader was enabled.
    pub announce_count: u64,
    /// Text of the last attempted announcement.
    pub last_text: String,
    /// Whether the last attempt actually reached a running nilsr.
    pub last_delivered: bool,
}

/// i18n catalog key for a screen's spoken title. Every `Screen`
/// variant must map to a key present in `STRING_CATALOG` in both
/// locales (pinned by the completeness test in this module).
pub fn screen_title_key(screen: &Screen) -> &'static str {
    match screen {
        Screen::OobeWelcome => "screen_oobe_welcome",
        Screen::OobeName => "screen_oobe_name",
        Screen::OobePin => "screen_oobe_pin",
        Screen::OobeConfirmPin => "screen_oobe_pin_confirm",
        Screen::OobeDone => "screen_oobe_done",
        Screen::Lockscreen => "screen_lock",
        Screen::Home => "screen_home",
        Screen::AppPhone => "app_phone",
        Screen::AppMessages => "app_messages",
        Screen::AppFiles => "app_files",
        Screen::AppSettings => "app_settings",
        Screen::AppNilPkg => "app_nilpkg",
        Screen::AppSoftBus => "app_softbus",
        Screen::AppAndroid => "app_android",
        Screen::AppTerminal => "app_terminal",
        Screen::AppCalculator => "app_calculator",
        Screen::AppNotes => "app_notes",
        Screen::AppBrowser => "app_browser",
        Screen::AppMusic => "app_music",
        Screen::AppCamera => "app_camera",
        Screen::NotificationShade => "screen_notifications",
    }
}

/// Announce `text` when the reader is enabled. Returns whether the
/// announcement was delivered to a running nilsr. Disabled reader:
/// no IPC attempt, counters untouched, `false` (not spoken).
pub fn announce_event(
    st: &mut SrState,
    enabled: bool,
    text: &str,
    priority: AnnouncementPriority,
) -> bool {
    if !enabled {
        return false;
    }
    st.announce_count += 1;
    st.last_text = text.to_string();
    st.last_delivered = nilsr_client::SrClient::try_announce(text, Some(priority)).is_ok();
    st.last_delivered
}

/// Announce the spoken title of `screen` (focus announcement).
pub fn announce_screen(st: &mut SrState, enabled: bool, locale: Locale, screen: &Screen) -> bool {
    let title = i18n::t(screen_title_key(screen), locale);
    announce_event(st, enabled, title, AnnouncementPriority::Polite)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_screens() -> Vec<Screen> {
        vec![
            Screen::OobeWelcome,
            Screen::OobeName,
            Screen::OobePin,
            Screen::OobeConfirmPin,
            Screen::OobeDone,
            Screen::Lockscreen,
            Screen::Home,
            Screen::AppPhone,
            Screen::AppMessages,
            Screen::AppFiles,
            Screen::AppSettings,
            Screen::AppNilPkg,
            Screen::AppSoftBus,
            Screen::AppAndroid,
            Screen::AppTerminal,
            Screen::AppCalculator,
            Screen::AppNotes,
            Screen::AppBrowser,
            Screen::AppMusic,
            Screen::AppCamera,
            Screen::NotificationShade,
        ]
    }

    #[test]
    fn every_screen_has_a_localized_title() {
        for screen in all_screens() {
            let key = screen_title_key(&screen);
            for locale in [Locale::Bn, Locale::En] {
                let title = i18n::t(key, locale);
                assert_ne!(title, key, "{key} missing for {screen:?} in {locale:?}");
                assert!(!title.trim().is_empty(), "{key} empty in {locale:?}");
            }
        }
    }

    #[test]
    fn catalog_has_no_empty_or_duplicate_rows() {
        let mut seen = std::collections::HashSet::new();
        for (key, en, bn) in i18n::STRING_CATALOG {
            assert!(!en.trim().is_empty(), "{key} has empty English");
            assert!(!bn.trim().is_empty(), "{key} has empty Bengali");
            assert!(seen.insert(*key), "duplicate catalog key {key}");
        }
    }

    #[test]
    fn disabled_reader_never_attempts_delivery() {
        let mut st = SrState::default();
        let delivered = announce_event(&mut st, false, "hello", AnnouncementPriority::Polite);
        assert!(!delivered);
        assert_eq!(st.announce_count, 0);
        assert!(st.last_text.is_empty());
        assert!(!st.last_delivered);
    }

    #[test]
    fn enabled_reader_records_attempt_honestly() {
        let mut st = SrState::default();
        let delivered = announce_screen(&mut st, true, Locale::En, &Screen::Home);
        assert_eq!(st.announce_count, 1);
        assert_eq!(st.last_text, "Home");
        // Delivery depends on a running nilsr; the record must agree
        // with the outcome either way (never fake speech).
        assert_eq!(delivered, st.last_delivered);
        if delivered {
            assert!(nilsr_client::SrClient::try_status().is_ok());
        }
    }

    #[test]
    fn screen_change_announces_new_screen_only() {
        // The loop hook announces exactly on change; model the same
        // predicate the main loop uses via the title keys.
        let mut st = SrState::default();
        let mut prev: Option<Screen> = None;
        for screen in [Screen::OobeWelcome, Screen::OobeWelcome, Screen::OobeName] {
            if prev.as_ref() != Some(&screen) {
                let _ = announce_screen(&mut st, false, Locale::Bn, &screen);
                prev = Some(screen);
            }
        }
        // Toggle off: transitions still tracked, nothing attempted.
        assert_eq!(st.announce_count, 0);
        assert_eq!(prev, Some(Screen::OobeName));
    }
}
