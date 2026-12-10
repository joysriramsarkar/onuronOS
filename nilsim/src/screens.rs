// nilsim/src/screens.rs — OnuronOS shell + Settings, built on the design system.
//
// Every screen here is laid out against the reference art in
// "docs/design/অনুরণ ওএস — অ্যাপ UI ডিজাইন-png/" (780x1592 = 2x this 390x796 canvas).
//
// The Terminal and Memories apps are deliberately NOT implemented here: they
// keep their pre-existing renderers (see main.rs / memories.rs), per the
// maintainer's instruction.

use super::ui;
use super::*;
use ui::*;

// ─── Native application registry (shared with the launcher) ─────────────────
pub struct NativeApp {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
}

/// Everything the device can launch (the designed home grid shows the first 12).
pub const ALL_APPS: [NativeApp; 16] = [
    NativeApp {
        id: "phone",
        label: "ফোন",
        icon: "phone",
    },
    NativeApp {
        id: "browser",
        label: "ব্রাউজার",
        icon: "globe",
    },
    NativeApp {
        id: "messages",
        label: "বার্তা",
        icon: "chat",
    },
    NativeApp {
        id: "files",
        label: "ফাইল",
        icon: "folder",
    },
    NativeApp {
        id: "settings",
        label: "সেটিংস",
        icon: "sliders",
    },
    NativeApp {
        id: "terminal",
        label: "টার্মিনাল",
        icon: "terminal",
    },
    NativeApp {
        id: "softbus",
        label: "সফটবাস",
        icon: "triangle",
    },
    NativeApp {
        id: "memories",
        label: "স্মৃতি",
        icon: "image",
    },
    NativeApp {
        id: "notes",
        label: "নোট",
        icon: "note",
    },
    NativeApp {
        id: "calculator",
        label: "ক্যালকুলেটর",
        icon: "keypad",
    },
    NativeApp {
        id: "nilpkg",
        label: "নীলপ্যাক",
        icon: "cube",
    },
    NativeApp {
        id: "music",
        label: "মিউজিক",
        icon: "music",
    },
    NativeApp {
        id: "camera",
        label: "ক্যামেরা",
        icon: "camera",
    },
    NativeApp {
        id: "services",
        label: "সেবা কেন্দ্র",
        icon: "shield",
    },
    NativeApp {
        id: "android",
        label: "অ্যান্ড্রয়েড",
        icon: "apk",
    },
    NativeApp {
        id: "update",
        label: "আপডেট",
        icon: "update",
    },
];

pub const NATIVE_APPS: [NativeApp; 12] = [
    NativeApp {
        id: "phone",
        label: "ফোন",
        icon: "phone",
    },
    NativeApp {
        id: "browser",
        label: "ব্রাউজার",
        icon: "globe",
    },
    NativeApp {
        id: "messages",
        label: "বার্তা",
        icon: "chat",
    },
    NativeApp {
        id: "files",
        label: "ফাইল",
        icon: "folder",
    },
    NativeApp {
        id: "settings",
        label: "সেটিংস",
        icon: "sliders",
    },
    NativeApp {
        id: "terminal",
        label: "টার্মিনাল",
        icon: "terminal",
    },
    NativeApp {
        id: "softbus",
        label: "সফটবাস",
        icon: "triangle",
    },
    NativeApp {
        id: "memories",
        label: "স্মৃতি",
        icon: "image",
    },
    NativeApp {
        id: "notes",
        label: "নোট",
        icon: "note",
    },
    NativeApp {
        id: "calculator",
        label: "ক্যালকুলেটর",
        icon: "keypad",
    },
    NativeApp {
        id: "nilpkg",
        label: "নীলপ্যাক",
        icon: "cube",
    },
    NativeApp {
        id: "android",
        label: "অ্যান্ড্রয়েড",
        icon: "apk",
    },
];

// ─── Small helpers ──────────────────────────────────────────────────────────
fn bn(n: impl ToString) -> String {
    to_bengali_digits(&n.to_string())
}

fn clear(p: &mut FramePainter) {
    let th = tp(p);
    p.fill_rect(0, 0, SW as u16, SH as u16, th.bg);
    ambient_glow(p);
}

/// Rounded square launcher tile with a vector icon.
fn app_tile(p: &mut FramePainter, x: i16, y: i16, icon_name: &str, label: &str, id: &str) {
    let th = tp(p);
    let s = 59u16;
    rr(p, x, y, s, s, 19, th.tile);
    icon(
        p,
        icon_name,
        (x + 30) as f32,
        (y + 30) as f32,
        26.0,
        th.icon,
    );
    text_center(p, x + 30, y + 64, 13.0, label, th.med, false);
    p.register_button(x, y, s, s + 16, id);
}

fn grid_x(col: i16) -> i16 {
    26 + col * 92
}

// ─── Home (HarmonyOS-style Live Service Cards + Native Grid + Dock) ────────
pub fn render_home(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);

    text(
        p,
        24,
        35,
        10.5,
        "OnuronOS · নীল-শাঁখা প্রো · HarmonyUX",
        th.dim,
        false,
    );

    let (hh, mm) = get_ist_time_parts();
    let clock = format!("{}:{}", bn(format!("{:02}", hh)), bn(format!("{:02}", mm)));
    text_center(p, SW / 2, 50, 44.0, &clock, th.text, true);

    let date = get_ist_date_str();
    text_center(p, SW / 2, 106, 13.5, &date, th.med, false);

    // Tapping the clock block opens the control centre.
    p.register_button(0, 38, SW as u16, 96, "open_control");

    // ── HarmonyOS Live Service Cards (সার্ভিস কার্ড) ────────────────────────
    // Left Service Card: Super Device + SoftBus state + Media capsule.
    // The status pill reads the real peer list: brass tint only when a peer
    // is actually registered, never a decorative "active" claim.
    let peers_connected = !state.softbus_peers.is_empty();
    glass_card(p, 16, 136, 174, 118, peers_connected);
    rr(
        p,
        28,
        148,
        34,
        34,
        11,
        if peers_connected {
            th.accent_soft
        } else {
            th.tile
        },
    );
    icon(p, "triangle", 45.0, 165.0, 18.0, th.accent);
    // Quick media play/pause pill in top-right of card (registered before card)
    rr(
        p,
        148,
        148,
        32,
        28,
        10,
        if state.music_playing {
            th.accent
        } else {
            th.tile
        },
    );
    icon(
        p,
        if state.music_playing { "pause" } else { "play" },
        164.0,
        162.0,
        14.0,
        if state.music_playing {
            th.on_accent
        } else {
            th.icon
        },
    );
    p.register_button(146, 146, 36, 32, "media_toggle");
    text(p, 28, 194, 15.0, "সুপার ডিভাইস", th.text, true);
    text(
        p,
        28,
        218,
        11.5,
        &format!("{}টি ডিভাইস · সফটবাস", bn(state.softbus_peers.len())),
        th.med,
        false,
    );
    rr(
        p,
        28,
        232,
        118,
        20,
        10,
        if peers_connected {
            th.accent_soft
        } else {
            th.tile
        },
    );
    text_center(
        p,
        87,
        236,
        9.5,
        if peers_connected {
            "SoftBus সক্রিয়"
        } else {
            "কোনো ডিভাইস নেই"
        },
        if peers_connected { th.accent } else { th.dim },
        true,
    );
    p.register_button(16, 136, 174, 118, "app:softbus");

    // Right Service Card: battery ring + Indian & Global Services Hub
    // (UPI / 112 / NavIC / Passkey). The ring is the real battery level;
    // it turns danger-coloured at the same ≤20% step as the status bar.
    glass_card(p, 198, 136, 176, 118, false);
    text(p, 210, 150, 13.5, "সেবা ও ব্যাটারি", th.text, true);
    text(p, 210, 172, 10.5, "UPI · ১১২ · NavIC", th.dim, false);
    let ring_col = if state.battery_level <= 20 {
        th.danger
    } else {
        th.accent
    };
    circle(p, 320.0, 206.0, 30.0, 6.0, th.track);
    arc(
        p,
        320.0,
        206.0,
        30.0,
        30.0,
        -std::f32::consts::FRAC_PI_2,
        -std::f32::consts::FRAC_PI_2 + (state.battery_level as f32 / 100.0) * std::f32::consts::TAU,
        6.0,
        ring_col,
    );
    text_center(
        p,
        320,
        198,
        15.0,
        &format!("{}%", bn(state.battery_level)),
        th.text,
        true,
    );
    p.register_button(198, 136, 176, 118, "app:services");

    // ── Native 4-Column App Grid (12 core tiles) ────────────────────────────
    for (i, a) in NATIVE_APPS.iter().enumerate() {
        let col = (i % 4) as i16;
        let row = (i / 4) as i16;
        let id = format!("app:{}", a.id);
        let x = grid_x(col);
        let y = 268 + row * 84;
        let s = 54u16;
        glass_card(p, x + 2, y, s, s, false);
        icon(p, a.icon, (x + 29) as f32, (y + 27) as f32, 24.0, th.icon);
        text_center(p, x + 29, y + 58, 12.0, a.label, th.med, false);
        p.register_button(x, y, s + 4, s + 16, &id);
    }

    // ── Android Compatibility Shelf (separate subsystem per AGENTS.md §1/§3) ─
    glass_card_full(p, 518, 58, false);
    rr(p, 28, 528, 38, 38, 12, th.accent_soft);
    icon(p, "apk", 47.0, 547.0, 19.0, th.accent);
    text(p, 78, 530, 13.0, "অ্যান্ড্রয়েড সামঞ্জস্য", th.text, true);
    text(p, 78, 550, 10.5, "আলাদা স্যান্ডবক্স · নিজস্ব অনুমতি", th.dim, false);
    icon(p, "chevron_r", 352.0, 547.0, 14.0, th.dim);
    p.register_button(16, 518, CARD_W, 58, "android_shelf");

    // ── System Telemetry Strip ──────────────────────────────────────────────
    card_full(p, 588, 56);
    let used = state.storage_usage().0;
    let used_label = if used == 0 {
        "—".to_string()
    } else {
        let mb = used / (1024 * 1024);
        if mb >= 1024 {
            format!(
                "{} GB",
                to_bengali_digits(&format!("{:.1}", mb as f64 / 1024.0))
            )
        } else {
            format!("{} MB", to_bengali_digits(&mb.to_string()))
        }
    };
    let stats = [
        (
            "ব্যাটারি",
            format!("{}%", to_bengali_digits(&state.battery_level.to_string())),
        ),
        ("স্টোরেজ", used_label),
        (
            "প্যাকেজ",
            format!(
                "{}টি",
                to_bengali_digits(&state.installed_pkgs.len().max(1).to_string())
            ),
        ),
    ];
    for (i, (label, value)) in stats.iter().enumerate() {
        let cx = 75 + i as i16 * 120;
        text_center(p, cx, 600, 10.5, label, th.dim, false);
        text_center(p, cx, 620, 15.5, value, th.text, true);
    }
    p.register_button(16, 588, CARD_W, 56, "set:battery");

    // ── HarmonyOS-style Floating Bottom Dock ────────────────────────────────
    rr(p, MARGIN, 656, CARD_W, 80, DOCK_R, th.dock);
    rrb(p, MARGIN, 656, CARD_W, 80, DOCK_R, th.border);
    p.fill_rect(MARGIN + 26, 657, CARD_W - 52, 1, th.specular);
    let dock_items = [
        ("phone", "ফোন", "app:phone"),
        ("chat", "বার্তা", "app:messages"),
        ("shield", "সেবা", "app:services"),
        ("cube", "সব অ্যাপ", "open_drawer"),
    ];
    for (i, (ic, label, id)) in dock_items.iter().enumerate() {
        let dx = 32 + i as i16 * 88;
        rr(p, dx, 666, 48, 48, 16, th.tile);
        rrb(p, dx, 666, 48, 48, 16, th.border);
        icon(
            p,
            ic,
            (dx + 24) as f32,
            690.0,
            22.0,
            if *id == "app:services" {
                th.accent
            } else {
                th.icon
            },
        );
        text_center(p, dx + 24, 718, 11.0, label, th.med, false);
        p.register_button(dx - 4, 662, 56, 72, id);
    }
}

// ─── Lock screen ────────────────────────────────────────────────────────────
pub fn render_lockscreen(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);

    let (hh, mm) = get_ist_time_parts();
    let clock = format!("{}:{}", bn(format!("{:02}", hh)), bn(format!("{:02}", mm)));
    text_center(p, SW / 2, 96, 54.0, &clock, th.text, true);
    let date = get_ist_date_str();
    text_center(p, SW / 2, 162, 14.5, &date, th.med, false);

    // Latest notification preview.
    card(p, 21, 212, 348, 76);
    if let Some(n) = state.notifications.first() {
        if state.lock_notifications {
            text(
                p,
                39,
                226,
                11.5,
                &format!("{} · {}", n.app, n.time),
                th.dim,
                false,
            );
            let title_fit = fit_text(p, &n.title, 13.5, true, 316);
            text(p, 39, 248, 13.5, &title_fit, th.text, true);
        } else {
            text(p, 39, 226, 11.5, "নোটিফিকেশন গোপন", th.dim, false);
            text(
                p,
                39,
                248,
                13.5,
                &format!(
                    "{} টি নতুন বার্তা — দেখতে আনলক করুন",
                    bn(state.notifications.len())
                ),
                th.med,
                true,
            );
        }
    } else {
        text(p, 39, 226, 11.5, "বার্তা · এখন", th.dim, false);
        text(p, 39, 248, 13.5, "কোনো নতুন বার্তা নেই", th.dim, false);
    }
    p.register_button(21, 212, 348, 76, "lock:notif_hint");

    text_center(p, SW / 2, 320, 15.0, "পিন দিন", th.text, true);

    // Four PIN dots.
    let filled = state.pin_input.chars().count();
    for i in 0..4 {
        let cx = SW / 2 - 33 + i as i16 * 22;
        if i < filled {
            disc(p, cx as f32, 352.0, 5.5, th.accent);
        } else {
            circle(p, cx as f32, 352.0, 5.0, 1.4, th.dim);
        }
    }
    if state.lock_error {
        text_center(
            p,
            SW / 2,
            368,
            11.5,
            "ভুল পিন, আবার চেষ্টা করুন",
            th.danger,
            false,
        );
    }

    let keys = ["১", "২", "৩", "৪", "৫", "৬", "৭", "৮", "৯", "*", "০", "#"];
    circular_keypad(p, 396, &keys, "pin");

    // Clean PIN/unlock hint well below keypad bottom (y=647), zero collision.
    let hint_w = 236u16;
    let hint_x = (SW - hint_w as i16) / 2;
    let hint_y = 668i16;
    rr(p, hint_x, hint_y, hint_w, 34, 17, th.card);
    rrb(p, hint_x, hint_y, hint_w, 34, 17, th.border);
    icon(
        p,
        "lock",
        (hint_x + 22) as f32,
        (hint_y + 17) as f32,
        13.0,
        th.accent,
    );
    text(
        p,
        hint_x + 36,
        hint_y + 10,
        11.5,
        "আনলক করতে ৪ অঙ্কের পিন দিন",
        th.med,
        false,
    );
    p.register_button(hint_x, hint_y, hint_w, 34, "lock:pin_hint");

    // Lockscreen Indian ERSS 112 emergency bypass pill (y=712..746, zero overlap).
    let em_label = "জরুরি কল · ১১২";
    let em_tw = text_w(p, 12.0, em_label, true);
    let em_w = (em_tw + 44).max(164) as u16;
    let em_x = (SW - em_w as i16) / 2;
    let em_y = 712i16;
    rr(p, em_x, em_y, em_w, 34, 17, th.card);
    rrb(p, em_x, em_y, em_w, 34, 17, th.danger);
    icon(
        p,
        "phone",
        (em_x + 20) as f32,
        (em_y + 17) as f32,
        13.0,
        th.danger,
    );
    text(p, em_x + 34, em_y + 9, 12.0, em_label, th.danger, true);
    p.register_button(em_x, em_y, em_w, 34, "lock:emergency");

    // Quiet bottom lock bar (visual anchor; gesture_bar is hidden on Lockscreen).
    rr(p, SW / 2 - 44, 772, 88, 4, 2, th.border);
}

// ─── Control centre / notification panel (HarmonyOS Split Control Panel) ────
pub fn render_control_center(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);

    text(p, 20, 44, 14.0, &get_ist_date_short(), th.text, true);
    // Super Device quick-open pill
    rr(p, 248, 38, 126, 28, 14, th.tile);
    rrb(p, 248, 38, 126, 28, 14, th.border);
    icon(p, "triangle", 264.0, 52.0, 14.0, th.accent);
    text(p, 278, 45, 11.5, "সুপার ডিভাইস", th.text, true);
    p.register_button(248, 38, 126, 28, "app:softbus");

    // 2×4 Quick Toggles (3.0 wide pills). Same eight toggles, same ids,
    // same on/off state sources as the old icon tiles — the label now
    // sits inside the pill, so state reads at a glance without hunting
    // for which glyph is brass-filled.
    let tiles: [(&str, &str, bool, &str); 8] = [
        ("wifi", "ওয়াই-ফাই", state.wifi_enabled, "tg:wifi"),
        ("bluetooth", "ব্লুটুথ", state.bt_enabled, "tg:bt"),
        ("torch", "টর্চ", state.torch_enabled, "tg:torch"),
        ("bell_off", "নীরব", state.volume_level == 0, "tg:silent"),
        ("rotate", "রোটেশন", state.rotation_lock, "tg:rotation"),
        ("airplane", "বিমান মোড", state.airplane, "tg:airplane"),
        ("cellular", "ডেটা", state.cellular_enabled, "tg:cellular"),
        ("leaf", "সাশ্রয়", state.battery_saver, "tg:saver"),
    ];
    for (i, (ic, label, on, id)) in tiles.iter().enumerate() {
        let col = (i % 2) as i16;
        let row = (i / 2) as i16;
        control_pill(
            p,
            16 + col * 184,
            76 + row * 52,
            174,
            46,
            ic,
            label,
            *on,
            id,
        );
    }

    // HarmonyOS Split Row: Left = Brightness, Right = Media Control.
    // The brightness track is a capsule now; its drag band in
    // `apps::drag_slider` moved with the card (y 290..358, x 28..178).
    card(p, 16, 290, 174, 68);
    text(p, 28, 302, 12.5, "উজ্জ্বলতা", th.text, true);
    let pv = format!("{}%", bn(state.brightness_level));
    text_right(p, 178, 302, 12.0, &pv, th.med, true);
    let bx = 28;
    let bw = 150;
    rr(p, bx, 338, bw as u16, 10, 5, th.track);
    let fw = ((bw as f32) * state.brightness_level as f32 / 100.0).max(10.0) as u16;
    rr(p, bx, 338, fw.min(bw as u16), 5, 5, th.accent);
    disc(
        p,
        (bx as f32 + fw.min(bw as u16) as f32).clamp(bx as f32 + 6.0, (bx + bw) as f32 - 6.0),
        343.0,
        6.0,
        0xFFF9EC,
    );
    p.register_button(16, 290, 174, 68, "sl:brightness");

    // Right Media Capsule
    card(p, 198, 290, 176, 68);
    text(p, 210, 301, 12.5, "মিডিয়া প্লেয়ার", th.text, true);
    text(
        p,
        210,
        318,
        10.5,
        if state.music_playing {
            "চলছে · Onuron Audio"
        } else {
            "বিরতি · Onuron Audio"
        },
        th.dim,
        false,
    );
    rr(p, 210, 335, 34, 22, 8, th.tile);
    icon(p, "prev", 227.0, 346.0, 13.0, th.icon);
    p.register_button(208, 333, 38, 26, "media_prev");

    rr(
        p,
        268,
        335,
        36,
        22,
        8,
        if state.music_playing {
            th.accent
        } else {
            th.tile
        },
    );
    icon(
        p,
        if state.music_playing { "pause" } else { "play" },
        286.0,
        346.0,
        13.0,
        if state.music_playing {
            th.on_accent
        } else {
            th.icon
        },
    );
    p.register_button(266, 333, 40, 26, "media_toggle");

    rr(p, 326, 335, 34, 22, 8, th.tile);
    icon(p, "next", 343.0, 346.0, 13.0, th.icon);
    p.register_button(324, 333, 38, 26, "media_next");
    p.register_button(198, 290, 176, 40, "app:music");

    // Super Device Quick Continuity Strip
    card_full(p, 370, 62);
    text(p, 28, 380, 11.5, "সুপার ডিভাইস কন্টিনিউইটি", th.med, true);
    let mut qx = 28;
    for (i, (name, _)) in state.softbus_peers.iter().take(3).enumerate() {
        let short = if name.contains("টিভি") {
            "টিভি"
        } else if name.contains("ল্যাপটপ") {
            "ল্যাপটপ"
        } else if name.contains("ট্যাবলেট") {
            "ট্যাবলেট"
        } else {
            name.split(' ').next().unwrap_or(name)
        };
        let id = format!("softbus:quick{}", i);
        qx += chip(p, qx, 396, short, i == 0, &id) + 6;
    }

    section_label(p, 438, "নোটিফিকেশন");
    if !state.notifications.is_empty() {
        text_right(
            p,
            SW - MARGIN,
            439,
            11.5,
            &format!("{} টি", bn(state.notifications.len())),
            th.dim,
            false,
        );
    }

    let mut y = 466;
    for (i, n) in state.notifications.iter().take(3).enumerate() {
        let h = 64u16;
        card_full(p, y, h);
        let tint = match n.icon.as_str() {
            "chat" => 0x3ECF8E,
            "phone" => 0x4AA3FF,
            "sliders" => 0xB79BFF,
            _ => 0x8FD3FF,
        };
        icon_tile_tint(p, 35, y + 11, &n.icon, tint);
        text(p, 85, y + 11, 12.0, &n.app, th.med, false);
        text_right(p, SW - 58, y + 11, 11.0, &n.time, th.med, false);
        rr(p, SW - 46, y + 8, 22, 22, 11, th.tile);
        icon(p, "close", (SW - 35) as f32, (y + 19) as f32, 11.0, th.med);
        p.register_button(SW - 50, y + 4, 30, 30, &format!("notif:dismiss:{}", i));
        let title_fit = fit_text(p, &n.title, 13.0, true, CARD_W as i16 - 92);
        text(p, 85, y + 36, 13.0, &title_fit, th.text, true);
        let id = format!("notif:open:{}", i);
        p.register_button(16, y, CARD_W, h, &id);
        y += h as i16 + 10;
    }
    if state.notifications.is_empty() {
        card_full(p, y, 80);
        text_center(
            p,
            SW / 2,
            y + 32,
            13.5,
            "কোনো নোটিফিকেশন নেই",
            th.dim,
            false,
        );
    }

    ghost_button(p, 696, "সব মুছুন", "notif_clear", true);
}

// ─── Recents ────────────────────────────────────────────────────────────────
/// Quintic-out ease for the Recents reveal: fast start, gentle landing.
/// Matches the memories spring's snappy character without the overshoot.
fn recents_ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(5)
}

fn canon_app_id(app_id: &str) -> &str {
    let clean = app_id.strip_prefix("app_").unwrap_or(app_id);
    if clean == "calc" {
        "calculator"
    } else {
        clean
    }
}

fn app_icon_for(app_id: &str) -> &'static str {
    let canon = canon_app_id(app_id);
    ALL_APPS
        .iter()
        .find(|a| a.id == canon || a.id == app_id)
        .map(|a| a.icon)
        .unwrap_or("cube")
}

#[derive(Clone, Copy)]
struct PreviewRect {
    x: i16,
    y: i16,
    w: u16,
    h: i16,
}

impl PreviewRect {
    fn new(x: i16, y: i16, w: u16, h: i16) -> Self {
        Self { x, y, w, h }
    }
}

fn preview_row(
    p: &mut FramePainter,
    r: PreviewRect,
    ic: &str,
    title: &str,
    sub: &str,
    right: Option<(&str, u32)>,
) {
    let th = tp(p);
    let PreviewRect { x, y, w, h } = r;
    rr(p, x + 8, y + (h - 26) / 2, 26, 26, 8, th.tile);
    icon(p, ic, (x + 21) as f32, (y + h / 2) as f32, 13.0, th.icon);
    let right_w = right
        .map(|(rt, _)| text_w(p, 9.5, rt, false) + 12)
        .unwrap_or(8);
    let max_title_w = (w as i16 - 46 - right_w).max(40);
    let t_fit = fit_text(p, title, 11.0, true, max_title_w);
    text(p, x + 40, y + 6, 11.0, &t_fit, th.text, true);
    let s_fit = fit_text(p, sub, 9.5, false, (w as i16 - 50).max(40));
    text(p, x + 40, y + 23, 9.5, &s_fit, th.med, false);
    if let Some((rt, col)) = right {
        text_right(p, x + w as i16 - 8, y + 7, 9.5, rt, col, true);
    }
}

fn render_recents_preview(
    p: &mut FramePainter,
    state: &SimState,
    app_id: &str,
    subtitle: &str,
    pv: PreviewRect,
) {
    let th = tp(p);
    let canon = canon_app_id(app_id);
    let PreviewRect {
        x: pv_x,
        y: pv_y,
        w: pv_w,
        h: pv_h_i,
    } = pv;
    let pv_h = pv_h_i.max(0) as u16;
    rr(p, pv_x, pv_y, pv_w, pv_h, 14, th.bg);
    rrb(p, pv_x, pv_y, pv_w, pv_h, 14, th.border);

    if pv_w < 130 || pv_h < 210 {
        icon(
            p,
            app_icon_for(app_id),
            (pv_x + pv_w as i16 / 2) as f32,
            (pv_y + pv_h as i16 / 2) as f32,
            34.0,
            th.dim,
        );
        return;
    }

    // Mini status bar & home pill inside each preview.
    let (hh, mm) = get_ist_time_parts();
    let mini_clk = format!("{}:{}", bn(format!("{:02}", hh)), bn(format!("{:02}", mm)));
    text(p, pv_x + 12, pv_y + 5, 9.0, &mini_clk, th.dim, true);
    text_right(
        p,
        pv_x + pv_w as i16 - 12,
        pv_y + 5,
        9.0,
        &format!("{}%", bn(state.battery_level)),
        th.dim,
        false,
    );
    rr(
        p,
        pv_x + pv_w as i16 / 2 - 18,
        pv_y + pv_h as i16 - 7,
        36,
        3,
        1,
        th.border,
    );

    let cx = pv_x + 10;
    let cw = pv_w.saturating_sub(20);
    let top = pv_y + 22;

    match canon {
        "phone" => {
            text(p, cx + 2, top, 13.0, "ফোন", th.text, true);
            rr(p, cx, top + 22, cw, 50, 10, th.card);
            rrb(p, cx, top + 22, cw, 50, 10, th.border);
            let (caller, csub, missed) = state
                .phone_recent
                .first()
                .map(|(n, t, m)| (n.as_str(), t.as_str(), *m))
                .unwrap_or(("অনিমেষ", "আজ", false));
            let c_label = if missed {
                format!("মিসড কল · {}", csub)
            } else {
                format!("কল · {}", csub)
            };
            preview_row(
                p,
                PreviewRect::new(cx, top + 24, cw, 46),
                "phone",
                caller,
                &c_label,
                None,
            );
            let num = if state.dial_number.is_empty() {
                "—".to_string()
            } else {
                fit_text(p, &bn(&state.dial_number), 14.0, true, cw as i16 - 8)
            };
            text_center(p, cx + cw as i16 / 2, top + 82, 14.0, &num, th.text, true);
            let keys = ["১", "২", "৩", "৪", "৫", "৬", "৭", "৮", "৯", "*", "০", "#"];
            let kw = ((cw as i16 - 16) / 3).max(28) as u16;
            let kh = 24u16;
            let kx0 = cx + (cw as i16 - (3 * kw as i16 + 16)) / 2;
            for (idx, k) in keys.iter().enumerate() {
                let c = (idx % 3) as i16;
                let r = (idx / 3) as i16;
                let bx = kx0 + c * (kw as i16 + 8);
                let by = top + 106 + r * (kh as i16 + 6);
                rr(p, bx, by, kw, kh, 8, th.tile);
                text_center(p, bx + kw as i16 / 2, by + 5, 10.5, k, th.text, true);
            }
            let call_y = top + 234;
            disc(
                p,
                (cx + cw as i16 / 2) as f32,
                call_y as f32,
                16.0,
                0x2FBF71,
            );
            icon(
                p,
                "phone",
                (cx + cw as i16 / 2) as f32,
                call_y as f32,
                13.0,
                0x08301C,
            );
        }
        "messages" => {
            text(p, cx + 2, top, 13.0, "বার্তা", th.text, true);
            rr(p, cx, top + 22, cw, 24, 12, th.card);
            rrb(p, cx, top + 22, cw, 24, 12, th.border);
            icon(
                p,
                "search",
                (cx + 14) as f32,
                (top + 34) as f32,
                10.0,
                th.dim,
            );
            text(p, cx + 26, top + 28, 9.5, "থ্রেড খুঁজুন", th.dim, false);
            let count = state.sms_threads.len().clamp(1, 3);
            let card_h = (count as u16) * 48;
            rr(p, cx, top + 54, cw, card_h, 11, th.card);
            rrb(p, cx, top + 54, cw, card_h, 11, th.border);
            if state.sms_threads.is_empty() {
                text_center(
                    p,
                    cx + cw as i16 / 2,
                    top + 72,
                    10.5,
                    "কোনো বার্তা নেই",
                    th.dim,
                    false,
                );
            } else {
                for (row_i, (name, body, tm)) in state.sms_threads.iter().take(3).enumerate() {
                    let ry = top + 54 + row_i as i16 * 48;
                    if row_i > 0 {
                        divider(p, cx + 10, ry, cw - 20);
                    }
                    preview_row(
                        p,
                        PreviewRect::new(cx, ry + 2, cw, 44),
                        "chat",
                        name,
                        body,
                        Some((tm.as_str(), th.dim)),
                    );
                }
            }
            let fy = top + 238;
            rr(p, cx + cw as i16 - 72, fy, 72, 24, 12, th.accent);
            text_center(
                p,
                cx + cw as i16 - 36,
                fy + 6,
                9.5,
                "+ নতুন",
                th.on_accent,
                true,
            );
        }
        "notes" => {
            text(p, cx + 2, top, 13.0, "নোট", th.text, true);
            let chips = ["সব", "কাজ", "ব্যক্তিগত"];
            let mut ch_x = cx;
            for (ci, cl) in chips.iter().enumerate() {
                let active = state.notes_filter == ci;
                let w_ch = text_w(p, 9.5, cl, true) + 14;
                rr(
                    p,
                    ch_x,
                    top + 22,
                    w_ch as u16,
                    18,
                    9,
                    if active { th.accent } else { th.tile },
                );
                text_center(
                    p,
                    ch_x + w_ch / 2,
                    top + 25,
                    9.5,
                    cl,
                    if active { th.on_accent } else { th.med },
                    active,
                );
                ch_x += w_ch + 6;
            }
            for (ni, n) in state.notes.iter().take(3).enumerate() {
                let ny = top + 48 + ni as i16 * 58;
                rr(p, cx, ny, cw, 50, 10, th.card);
                rrb(p, cx, ny, cw, 50, 10, th.border);
                rr(p, cx + 8, ny + 10, 3, 30, 1, n.color);
                let tf = fit_text(p, &n.title, 11.0, true, cw as i16 - 24);
                let cf = fit_text(p, &n.content, 9.5, false, cw as i16 - 24);
                text(p, cx + 17, ny + 8, 11.0, &tf, th.text, true);
                text(p, cx + 17, ny + 26, 9.5, &cf, th.med, false);
            }
            if state.notes.is_empty() {
                text_center(
                    p,
                    cx + cw as i16 / 2,
                    top + 110,
                    10.5,
                    "কোনো নোট নেই",
                    th.dim,
                    false,
                );
            }
        }
        "music" => {
            text(p, cx + 2, top, 13.0, "মিউজিক", th.text, true);
            rr(p, cx + 8, top + 24, cw - 16, 122, 12, th.card);
            rrb(p, cx + 8, top + 24, cw - 16, 122, 12, th.border);
            let mcx = (cx + cw as i16 / 2) as f32;
            let mcy = (top + 85) as f32;
            for r in [18.0f32, 30.0, 42.0] {
                circle(p, mcx, mcy, r, 1.0, th.border);
            }
            icon(p, "music", mcx, mcy, 22.0, th.icon);
            let track = if !state.media_live_title.is_empty() {
                state.media_live_title.clone()
            } else {
                state
                    .tracks()
                    .get(state.music_track_idx)
                    .map(|(n, _)| n.clone())
                    .unwrap_or_else(|| "আমার সোনার বাংলা".to_string())
            };
            let t_fit = fit_text(p, &track, 11.5, true, cw as i16 - 8);
            text_center(
                p,
                cx + cw as i16 / 2,
                top + 156,
                11.5,
                &t_fit,
                th.text,
                true,
            );
            text_center(
                p,
                cx + cw as i16 / 2,
                top + 174,
                9.5,
                "/data/music",
                th.dim,
                false,
            );
            rr(p, cx + 6, top + 194, cw - 12, 4, 2, th.track);
            let played = if state.music_playing {
                ((state.media_progress_ticks as i16) % (cw as i16 - 12).max(1)).max(16) as u16
            } else {
                24
            };
            rr(p, cx + 6, top + 194, played.min(cw - 12), 4, 2, th.accent);
            let ctl_y = (top + 228) as f32;
            icon(p, "prev", mcx - 42.0, ctl_y, 14.0, th.text);
            disc(p, mcx, ctl_y, 18.0, th.accent);
            icon(
                p,
                if state.music_playing { "pause" } else { "play" },
                mcx,
                ctl_y,
                14.0,
                th.on_accent,
            );
            icon(p, "next", mcx + 42.0, ctl_y, 14.0, th.text);
        }
        "browser" => {
            text(p, cx + 2, top, 13.0, "ব্রাউজার", th.text, true);
            rr(p, cx, top + 22, cw, 26, 10, th.card);
            rrb(p, cx, top + 22, cw, 26, 10, th.border);
            icon(
                p,
                "globe",
                (cx + 15) as f32,
                (top + 35) as f32,
                11.0,
                th.accent,
            );
            let url = if state.browser_url.is_empty() {
                "onuron://start"
            } else {
                &state.browser_url
            };
            let u_fit = fit_text(p, url, 10.0, false, cw as i16 - 32);
            text(p, cx + 26, top + 29, 10.0, &u_fit, th.text, false);

            if state.browser_page_open {
                rr(p, cx, top + 56, cw, 188, 10, th.tile);
                rrb(p, cx, top + 56, cw, 188, 10, th.border);
                let bt = fit_text(p, &state.browser_title, 12.0, true, cw as i16 - 20);
                text_center(p, cx + cw as i16 / 2, top + 98, 12.0, &bt, th.text, true);
                text_center(p, cx + cw as i16 / 2, top + 120, 9.5, &u_fit, th.med, false);
                rr(p, cx + 20, top + 148, cw - 40, 6, 3, th.border);
                rr(p, cx + 32, top + 162, cw - 64, 6, 3, th.border);
            } else {
                let shortcuts = [
                    ("bookmark", "বুকমার্ক"),
                    ("globe", "ওয়েব"),
                    ("note", "সংবাদ"),
                    ("globe", "মানচিত্র"),
                ];
                let sw_tile = ((cw as i16 - 18) / 4).max(36) as u16;
                for (si, (ic, lbl)) in shortcuts.iter().enumerate() {
                    let sx = cx + si as i16 * (sw_tile as i16 + 6);
                    rr(p, sx, top + 56, sw_tile, 38, 10, th.card);
                    rrb(p, sx, top + 56, sw_tile, 38, 10, th.border);
                    icon(
                        p,
                        ic,
                        (sx + sw_tile as i16 / 2) as f32,
                        (top + 75) as f32,
                        14.0,
                        th.icon,
                    );
                    let lf = fit_text(p, lbl, 8.5, false, sw_tile as i16 + 2);
                    text_center(
                        p,
                        sx + sw_tile as i16 / 2,
                        top + 97,
                        8.5,
                        &lf,
                        th.med,
                        false,
                    );
                }
                rr(p, cx, top + 118, cw, 104, 10, th.card);
                rrb(p, cx, top + 118, cw, 104, 10, th.border);
                if state.browser_history.is_empty() {
                    text_center(
                        p,
                        cx + cw as i16 / 2,
                        top + 160,
                        10.0,
                        "কোনো ইতিহাস নেই",
                        th.dim,
                        false,
                    );
                } else {
                    for (hi, h) in state.browser_history.iter().rev().take(2).enumerate() {
                        let hy = top + 122 + hi as i16 * 48;
                        preview_row(
                            p,
                            PreviewRect::new(cx, hy, cw, 44),
                            "globe",
                            &h.title,
                            &h.url,
                            None,
                        );
                    }
                }
            }
        }
        "calculator" => {
            text(p, cx + 2, top, 13.0, "ক্যালকুলেটর", th.text, true);
            let expr = if state.calc_expr == "০" || state.calc_expr == "0" {
                ""
            } else {
                &state.calc_expr
            };
            let res = if state.calc_result.is_empty() {
                "০"
            } else {
                &state.calc_result
            };
            if !expr.is_empty() {
                let ef = fit_text(p, expr, 10.5, false, cw as i16 - 8);
                text_right(p, cx + cw as i16 - 4, top + 24, 10.5, &ef, th.dim, false);
            }
            let rf = fit_text(p, res, 26.0, true, cw as i16 - 8);
            text_right(p, cx + cw as i16 - 4, top + 40, 26.0, &rf, th.text, true);
            divider(p, cx, top + 78, cw);
            let rows = [
                ["AC", "(", ")", "÷"],
                ["৭", "৮", "৯", "×"],
                ["৪", "৫", "৬", "−"],
                ["১", "২", "৩", "+"],
                ["০", ".", "⌫", "="],
            ];
            let bw = ((cw as i16 - 18) / 4).max(34) as u16;
            let bh = 28u16;
            let kx0 = cx + (cw as i16 - (4 * bw as i16 + 18)) / 2;
            for (r, row) in rows.iter().enumerate() {
                for (c, lbl) in row.iter().enumerate() {
                    let bx = kx0 + c as i16 * (bw as i16 + 6);
                    let by = top + 88 + r as i16 * (bh as i16 + 5);
                    let is_eq = *lbl == "=";
                    let is_op = ["÷", "×", "−", "+"].contains(lbl);
                    let fill = if is_eq {
                        th.accent
                    } else if is_op {
                        th.tile
                    } else {
                        th.card
                    };
                    rr(p, bx, by, bw, bh, 9, fill);
                    if !is_eq && !is_op {
                        rrb(p, bx, by, bw, bh, 9, th.border);
                    }
                    text_center(
                        p,
                        bx + bw as i16 / 2,
                        by + 6,
                        11.0,
                        lbl,
                        if is_eq { th.on_accent } else { th.text },
                        true,
                    );
                }
            }
        }
        "settings" => {
            text(p, cx + 2, top, 13.0, "সেটিংস", th.text, true);
            let wifi_s = if state.wifi_enabled {
                "চালু"
            } else {
                "বন্ধ"
            };
            let bt_s = if state.bt_enabled {
                "চালু"
            } else {
                "বন্ধ"
            };
            let theme_s = match state.theme_mode {
                0 => "লাইট",
                2 => "AMOLED",
                3 => "অটো",
                _ => "ডার্ক",
            };
            let bat_s = format!("{}%", bn(state.battery_level));
            let rows = [
                ("globe", "নেটওয়ার্ক", "ওয়াই-ফাই, ভিপিএন", wifi_s),
                ("bluetooth", "ব্লুটুথ", "সংযুক্ত ডিভাইস", bt_s),
                ("sliders", "ডিসপ্লে", theme_s, ""),
                ("battery", "ব্যাটারি", "সিস্টেম শক্তি", bat_s.as_str()),
            ];
            rr(p, cx, top + 24, cw, 200, 11, th.card);
            rrb(p, cx, top + 24, cw, 200, 11, th.border);
            for (ri, (ic, title, sub, val)) in rows.iter().enumerate() {
                let ry = top + 26 + ri as i16 * 49;
                if ri > 0 {
                    divider(p, cx + 10, ry - 1, cw - 20);
                }
                let right = if val.is_empty() {
                    None
                } else {
                    Some((*val, th.accent))
                };
                preview_row(p, PreviewRect::new(cx, ry, cw, 46), ic, title, sub, right);
            }
        }
        "softbus" => {
            text(p, cx + 2, top, 13.0, "সুপার ডিভাইস", th.text, true);
            rr(p, cx, top + 22, cw, 52, 10, th.card);
            rrb(p, cx, top + 22, cw, 52, 10, th.border);
            let peer_sub = format!("নিকটবর্তী পিয়ার: {}টি", bn(state.softbus_peers.len()));
            preview_row(
                p,
                PreviewRect::new(cx, top + 24, cw, 48),
                "triangle",
                "এই ডিভাইস · Onuron",
                &peer_sub,
                None,
            );

            let ph = (state.softbus_peers.len().clamp(1, 3) as u16) * 48;
            rr(p, cx, top + 82, cw, ph, 10, th.card);
            rrb(p, cx, top + 82, cw, ph, 10, th.border);
            for (pi, (pname, pstat)) in state.softbus_peers.iter().take(3).enumerate() {
                let py = top + 82 + pi as i16 * 48;
                if pi > 0 {
                    divider(p, cx + 10, py, cw - 20);
                }
                preview_row(
                    p,
                    PreviewRect::new(cx, py + 2, cw, 44),
                    if pi == 2 { "tv" } else { "triangle" },
                    pname,
                    "ক্লিপবোর্ড · টাস্ক হ্যান্ডঅফ",
                    Some((pstat.as_str(), th.accent)),
                );
            }
            let sy = top + 90 + ph as i16;
            rr(p, cx, sy, cw, 34, 10, th.card);
            rrb(p, cx, sy, cw, 34, 10, th.border);
            text(p, cx + 10, sy + 10, 10.0, "ক্লিপবোর্ড সিঙ্ক", th.text, false);
            text_right(
                p,
                cx + cw as i16 - 10,
                sy + 10,
                10.0,
                if state.clipboard_sync {
                    "চালু"
                } else {
                    "বন্ধ"
                },
                th.accent,
                true,
            );
        }
        "services" => {
            text(p, cx + 2, top, 13.0, "সেবা কেন্দ্র", th.text, true);
            rr(p, cx, top + 22, cw, 68, 10, th.card);
            rrb(p, cx, top + 22, cw, 68, 10, th.border);
            preview_row(
                p,
                PreviewRect::new(cx, top + 24, cw, 42),
                "shield",
                "UPI ও ইন্টেন্ট রাউটার",
                &state.service_intent_status,
                None,
            );
            let psp = if state.service_psp_registered {
                "PSP যুক্ত"
            } else {
                "NPCI"
            };
            rr(p, cx + 10, top + 68, 72, 16, 8, th.accent);
            text_center(p, cx + 46, top + 70, 8.5, psp, th.on_accent, true);

            rr(p, cx, top + 98, cw, 54, 10, th.card);
            rrb(p, cx, top + 98, cw, 54, 10, th.border);
            preview_row(
                p,
                PreviewRect::new(cx, top + 102, cw, 46),
                "phone",
                "জরুরি সেবা ১১২ · ৯১১",
                "ERSS ভারত ও গ্লোবাল",
                None,
            );

            rr(p, cx, top + 160, cw, 58, 10, th.card);
            rrb(p, cx, top + 160, cw, 58, 10, th.border);
            preview_row(
                p,
                PreviewRect::new(cx, top + 164, cw, 48),
                "lock",
                "NavIC ও Passkey",
                &state.navic_fix_summary,
                Some((
                    if state.passkey_enrolled {
                        "সক্রিয়"
                    } else {
                        "প্রস্তুত"
                    },
                    th.accent,
                )),
            );
        }
        "camera" => {
            let vf_h = pv_h.saturating_sub(102);
            rr(p, cx, top, cw, vf_h, 12, 0x05070D);
            rrb(p, cx, top, cw, vf_h, 12, th.border);
            icon(
                p,
                "camera",
                (cx + cw as i16 / 2) as f32,
                (top + vf_h as i16 / 2 - 8) as f32,
                28.0,
                th.border,
            );
            let z_y = top + vf_h as i16 - 26;
            rr(p, cx + cw as i16 / 2 - 18, z_y, 36, 18, 9, 0x0D1220);
            text_center(
                p,
                cx + cw as i16 / 2,
                z_y + 3,
                9.5,
                &state.camera_zoom,
                th.med,
                false,
            );
            let sy = top + vf_h as i16 + 32;
            disc(p, (cx + cw as i16 / 2) as f32, sy as f32, 18.0, th.accent);
            disc(p, (cx + cw as i16 / 2) as f32, sy as f32, 14.0, 0xFFF9EC);
        }
        "files" => {
            text(p, cx + 2, top, 13.0, "ফাইল", th.text, true);
            rr(p, cx, top + 22, cw, 22, 8, th.tile);
            let pf = fit_text(p, &state.current_path, 10.0, false, cw as i16 - 16);
            text(p, cx + 8, top + 26, 10.0, &pf, th.med, false);
            let entries = state.fs_list();
            let fh = (entries.len().clamp(1, 4) as u16) * 46;
            rr(p, cx, top + 52, cw, fh, 10, th.card);
            rrb(p, cx, top + 52, cw, fh, 10, th.border);
            for (fi, (fname, fmeta, is_dir)) in entries.iter().take(4).enumerate() {
                let fy = top + 52 + fi as i16 * 46;
                if fi > 0 {
                    divider(p, cx + 10, fy, cw - 20);
                }
                preview_row(
                    p,
                    PreviewRect::new(cx, fy + 1, cw, 44),
                    if *is_dir { "folder" } else { "file" },
                    fname,
                    fmeta,
                    None,
                );
            }
        }
        "nilpkg" => {
            text(p, cx + 2, top, 13.0, "নীলপ্যাক", th.text, true);
            let pkgs = state.package_list();
            let ph = (pkgs.len().clamp(1, 3) as u16) * 48;
            rr(p, cx, top + 24, cw, ph, 10, th.card);
            rrb(p, cx, top + 24, cw, ph, 10, th.border);
            for (pi, (pname, pmeta, pact)) in pkgs.iter().take(3).enumerate() {
                let py = top + 24 + pi as i16 * 48;
                if pi > 0 {
                    divider(p, cx + 10, py, cw - 20);
                }
                preview_row(
                    p,
                    PreviewRect::new(cx, py + 2, cw, 44),
                    "cube",
                    pname,
                    pmeta,
                    Some((pact.as_str(), th.accent)),
                );
            }
            let ky = top + 34 + ph as i16;
            rr(p, cx, ky, cw, 34, 10, th.card);
            rrb(p, cx, ky, cw, 34, 10, th.border);
            text(p, cx + 10, ky + 10, 10.0, "প্রকাশকের কী", th.text, true);
            text_right(
                p,
                cx + cw as i16 - 10,
                ky + 10,
                9.5,
                if state.publisher_verified {
                    "যাচাই করা"
                } else {
                    "যাচাই বাকি"
                },
                th.med,
                false,
            );
        }
        "terminal" => {
            text(p, cx + 2, top, 13.0, "টার্মিনাল", th.text, true);
            rr(p, cx, top + 24, cw, 224, 10, 0x070B18);
            rrb(p, cx, top + 24, cw, 224, 10, th.border);
            text(p, cx + 8, top + 32, 9.5, "joy@onuron:~$", 0x4FA97D, true);
            let lines: Vec<&TermLine> = state
                .term_lines
                .iter()
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            for (li, line) in lines.iter().enumerate() {
                let ly = top + 52 + li as i16 * 22;
                let lf = fit_text(p, &line.text, 9.0, false, cw as i16 - 16);
                text(p, cx + 8, ly, 9.0, &lf, line.color, false);
            }
            let cmd = format!("$ {}_", state.term_input);
            let cf = fit_text(p, &cmd, 9.5, false, cw as i16 - 16);
            text(p, cx + 8, top + 174, 9.5, &cf, 0xF4EEE2, false);
        }
        "memories" => {
            text(p, cx + 2, top, 13.0, "স্মৃতি", th.text, true);
            let tile_w = ((cw as i16 - 8) / 2).max(40) as u16;
            let tile_h = 88u16;
            let tints = [0x263554u32, 0x472E44, 0x21443A, 0x4E3D22];
            for (mi, tint) in tints.iter().enumerate() {
                let c = (mi % 2) as i16;
                let r = (mi / 2) as i16;
                let tx = cx + c * (tile_w as i16 + 8);
                let ty = top + 24 + r * (tile_h as i16 + 8);
                rr(p, tx, ty, tile_w, tile_h, 10, *tint);
                rrb(p, tx, ty, tile_w, tile_h, 10, th.border);
                icon(
                    p,
                    "image",
                    (tx + tile_w as i16 / 2) as f32,
                    (ty + tile_h as i16 / 2) as f32,
                    22.0,
                    th.icon,
                );
            }
            rr(p, cx, top + 220, cw, 32, 10, th.card);
            rrb(p, cx, top + 220, cw, 32, 10, th.border);
            text_center(
                p,
                cx + cw as i16 / 2,
                top + 229,
                10.0,
                "ফটো অ্যালবাম ও ক্লাউড ব্যাকআপ",
                th.med,
                false,
            );
        }
        "android" => {
            text(p, cx + 2, top, 13.0, "অ্যান্ড্রয়েড", th.text, true);
            rr(p, cx, top + 22, cw, 36, 10, th.card);
            rrb(p, cx, top + 22, cw, 36, 10, th.border);
            text(
                p,
                cx + 10,
                top + 33,
                10.0,
                "কম্প্যাটিবিলিটি স্যান্ডবক্স",
                th.text,
                true,
            );
            text_right(
                p,
                cx + cw as i16 - 10,
                top + 33,
                9.5,
                if state.android_enabled {
                    "চালু"
                } else {
                    "বন্ধ"
                },
                th.accent,
                true,
            );
            if let Some(idx) = state.android_running_app {
                let name = state
                    .android_store_apps
                    .get(idx)
                    .map(|a| a.name.as_str())
                    .unwrap_or("অ্যান্ড্রয়েড অ্যাপ");
                rr(p, cx, top + 66, cw, 160, 11, th.tile);
                rrb(p, cx, top + 66, cw, 160, 11, th.border);
                let nf = fit_text(p, name, 12.0, true, cw as i16 - 20);
                text_center(p, cx + cw as i16 / 2, top + 124, 12.0, &nf, th.text, true);
                text_center(
                    p,
                    cx + cw as i16 / 2,
                    top + 146,
                    9.5,
                    "বিচ্ছিন্ন স্যান্ডবক্সে চলছে",
                    th.dim,
                    false,
                );
            } else {
                let apps = state.android_installed_apps();
                let ah = (apps.len().clamp(1, 3) as u16) * 48;
                rr(p, cx, top + 66, cw, ah, 10, th.card);
                rrb(p, cx, top + 66, cw, ah, 10, th.border);
                for (ai, (aname, _pkg)) in apps.iter().take(3).enumerate() {
                    let ay = top + 66 + ai as i16 * 48;
                    if ai > 0 {
                        divider(p, cx + 10, ay, cw - 20);
                    }
                    preview_row(
                        p,
                        PreviewRect::new(cx, ay + 2, cw, 44),
                        "apk",
                        aname,
                        "অ্যান্ড্রয়েড অ্যাপ",
                        Some(("খুলুন", th.accent)),
                    );
                }
            }
            let by = top + 228;
            rr(p, cx + cw as i16 - 86, by, 86, 24, 12, th.accent);
            text_center(
                p,
                cx + cw as i16 - 43,
                by + 6,
                9.5,
                "APK ইনস্টল",
                th.on_accent,
                true,
            );
        }
        "update" => {
            text(p, cx + 2, top, 13.0, "সিস্টেম আপডেট", th.text, true);
            rr(p, cx + cw as i16 / 2 - 26, top + 28, 52, 52, 14, th.card);
            rrb(p, cx + cw as i16 / 2 - 26, top + 28, 52, 52, 14, th.border);
            text_center(p, cx + cw as i16 / 2, top + 38, 24.0, "অ", th.icon, true);
            rr(p, cx, top + 92, cw, 74, 10, th.card);
            rrb(p, cx, top + 92, cw, 74, 10, th.border);
            text(p, cx + 10, top + 102, 10.5, "বর্তমান সংস্করণ", th.text, false);
            text_right(
                p,
                cx + cw as i16 - 10,
                top + 102,
                10.5,
                "১.৭.০",
                th.med,
                false,
            );
            divider(p, cx + 10, top + 129, cw - 20);
            text(p, cx + 10, top + 139, 10.5, "শেষ পরীক্ষা", th.text, false);
            text_right(
                p,
                cx + cw as i16 - 10,
                top + 139,
                10.5,
                &state.update_checked,
                th.med,
                false,
            );
            let us = fit_text(p, &state.update_status, 10.0, false, cw as i16 - 8);
            text_center(p, cx + cw as i16 / 2, top + 184, 10.0, &us, th.med, false);
        }
        _ => {
            rr(p, cx, top + 28, cw, 160, 12, th.card);
            rrb(p, cx, top + 28, cw, 160, 12, th.border);
            icon(
                p,
                app_icon_for(app_id),
                (cx + cw as i16 / 2) as f32,
                (top + 96) as f32,
                36.0,
                th.icon,
            );
            let sf = fit_text(p, subtitle, 10.5, false, cw as i16 - 16);
            text_center(p, cx + cw as i16 / 2, top + 138, 10.5, &sf, th.med, false);
        }
    }
}

pub fn render_recents(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);

    // Entry reveal: the header slides down and every card rises from below
    // while growing into its settled rect, staggered left-to-right.
    // `recents_anim` is driven once per frame by the interactive loop and
    // sits at 1.0 for headless paints (export, selftest walkthrough).
    let reveal = recents_ease(state.recents_anim);

    // Header: title + live count.
    let hy = 50 + ((1.0 - reveal) * 16.0) as i16;
    text(p, MARGIN, hy, 15.5, "সাম্প্রতিক", th.text, true);
    if !state.recent_apps.is_empty() {
        text_right(
            p,
            SW - MARGIN,
            hy + 1,
            12.0,
            &format!("{} টি অ্যাপ", bn(state.recent_apps.len())),
            th.med,
            false,
        );
    }

    // Recents is a horizontal card rail driven continuously by
    // `(state.recents_rail_x - state.recents_drag_dx)`, matching the spring and
    // drag geometry in main.rs pixel-for-pixel (and falling back to
    // `recents_scroll_offset * 286.0` when settled/headless).
    let max_offset = state.recent_apps.len().saturating_sub(1);
    let offset = state.recents_scroll_offset.min(max_offset);
    let rail_x = if state.recents_drag_dx == 0.0
        && state.recents_drag_dy == 0.0
        && state.recents_drag_idx.is_none()
        && (state.recents_rail_x - offset as f32 * 286.0).abs() < 0.01
    {
        offset as f32 * 286.0
    } else {
        state.recents_rail_x - state.recents_drag_dx
    };

    for (i, (app_id, name, subtitle, _)) in state.recent_apps.iter().enumerate() {
        let base_x = 60.0 - rail_x + i as f32 * 286.0;
        let card_cx = base_x + 134.0;
        let dist = ((card_cx - 194.0).abs() / 286.0).min(1.0);
        let depth_scale = 1.0 - 0.07 * dist;

        let t = recents_ease(((state.recents_anim - i as f32 * 0.08) / 0.62).clamp(0.0, 1.0));
        let w = (268.0 * (0.68 + 0.32 * t) * depth_scale).round().max(1.0) as u16;
        let h = (470.0 * (0.80 + 0.20 * t) * depth_scale).round().max(1.0) as u16;
        let lift_y = if state.recents_drag_idx == Some(i) && state.recents_drag_dy < 0.0 {
            state.recents_drag_dy
        } else {
            0.0
        };
        let dx = (base_x + (268.0 - w as f32) / 2.0).round() as i16;
        let dy = (90.0 + (470.0 - h as f32) / 2.0 + (1.0 - t) * 36.0 + lift_y).round() as i16;

        let on_screen = dx + (w as i16) > 0 && dx < SW;
        if on_screen {
            rr(p, dx, dy, w, h, 20, th.card);
            rrb(p, dx, dy, w, h, 20, th.border);

            // Card header: app icon badge + name + close pill.
            let glyph = app_icon_for(app_id);
            rr(p, dx + 14, dy + 13, 24, 24, 8, th.tile);
            icon(p, glyph, (dx + 26) as f32, (dy + 25) as f32, 13.0, th.icon);
            let title_fit = fit_text(p, name, 14.0, true, (w as i16 - 92).max(40));
            text(p, dx + 44, dy + 16, 14.0, &title_fit, th.text, true);

            // Per-card close pill registered before the card button so tap-to-close wins.
            rr(p, dx + w as i16 - 40, dy + 13, 24, 24, 12, th.tile);
            icon(
                p,
                "close",
                (dx + w as i16 - 28) as f32,
                (dy + 25) as f32,
                11.0,
                th.med,
            );
        }
        p.register_button(
            dx + w as i16 - 44,
            dy + 9,
            32,
            32,
            &format!("rec_close:{}", app_id),
        );

        if on_screen && w > 36 && h > 72 {
            let pv_x = dx + 14;
            let pv_y = dy + 46;
            let pv_w = w - 28;
            let pv_h = h - 62;
            render_recents_preview(
                p,
                state,
                app_id,
                subtitle,
                PreviewRect::new(pv_x, pv_y, pv_w, pv_h as i16),
            );
        }

        let id = format!("rec:{}", app_id);
        p.register_button(dx, dy, w, h, &id);
    }

    if state.recent_apps.is_empty() {
        text_center(
            p,
            SW / 2,
            320,
            13.5,
            "কোনো সাম্প্রতিক অ্যাপ চালু নেই",
            th.dim,
            false,
        );
    } else {
        text_center(p, SW / 2, 626, 11.0, "বন্ধ করতে কার্ড উপরে টানুন", th.dim, false);
    }

    // Position dots: the active page is a brass pill, the rest quiet dots.
    let len = state.recent_apps.len();
    if len > 1 {
        let active_dot = ((rail_x / 286.0).round() as isize).clamp(0, max_offset as isize) as usize;
        let gap = 10i16;
        let widths: Vec<i16> = (0..len)
            .map(|i| if i == active_dot { 16 } else { 6 })
            .collect();
        let total: i16 = widths.iter().sum::<i16>() + gap * (len as i16 - 1);
        let mut dx = SW / 2 - total / 2;
        for (i, &w_) in widths.iter().enumerate() {
            if i == active_dot {
                rr(p, dx, 662, w_ as u16, 6, 3, th.accent);
            } else {
                rr(p, dx, 662, w_ as u16, 6, 3, th.dim);
            }
            dx += w_ + gap;
        }
    }

    primary_button(p, 700, "সব বন্ধ করুন", "recents_clear");
}

// ─── Power menu ─────────────────────────────────────────────────────────────
pub fn render_power_menu(p: &mut FramePainter, _state: &SimState) {
    let th = tp(p);
    clear(p);
    text(p, 24, 60, 28.5, "পাওয়ার", th.text, true);
    text(p, 24, 100, 12.0, "ডিভাইস বন্ধ বা রিস্টার্ট করুন", th.dim, false);
    let items = [
        ("বন্ধ করুন", "power_off"),
        ("রিস্টার্ট", "power_restart"),
        ("রিকভারি মোড", "power_recovery"),
        ("বাতিল", "power_cancel"),
    ];
    for (i, (label, id)) in items.iter().enumerate() {
        let y = 252 + i as i16 * 66;
        let ghost = *id == "power_cancel";
        let colour = match *id {
            "power_off" => th.danger,
            "power_recovery" => th.warn,
            _ => th.text,
        };
        rr(p, 25, y, 340, 56, 18, th.card);
        if ghost {
            rrb(p, 25, y, 340, 56, 18, th.border);
            text_center(p, SW / 2, y + 16, 15.0, label, th.med, true);
        } else {
            text_center(p, SW / 2, y + 16, 15.0, label, colour, true);
        }
        p.register_button(25, y, 340, 56, id);
    }
}

// ─── OOBE ───────────────────────────────────────────────────────────────────
pub fn render_oobe(p: &mut FramePainter, state: &SimState, step: u8) {
    let th = tp(p);
    clear(p);

    match step {
        0 => {
            rr(p, 130, 171, 129, 130, 34, th.card);
            rrb(p, 130, 171, 129, 130, 34, th.border);
            text_center(p, SW / 2, 200, 62.0, "অ", th.icon, true);
            text_center(p, SW / 2, 336, 29.0, "স্বাগতম", th.text, true);
            text_center(
                p,
                SW / 2,
                388,
                13.5,
                "অনুরণ ওএস-এ আপনাকে স্বাগতম",
                th.med,
                false,
            );
            dots(p, 429, 3, 0);
            primary_button(p, 708, "শুরু করুন", "oobe_next");
        }
        1 => {
            text(p, 24, 60, 27.0, "ভাষা বেছে নিন", th.text, true);
            card_full(p, 130, 144);
            let langs = [("বাংলা", "বাংলা ইন্টারফেস"), ("English", "English interface")];
            for (i, (name, sub)) in langs.iter().enumerate() {
                let y = 130 + i as i16 * 72;
                icon_tile(p, 35, y + 16, "globe");
                text(p, 85, y + 14, 15.5, name, th.text, true);
                text(p, 85, y + 38, 12.5, sub, th.med, false);
                if state.oobe_lang == i {
                    icon(p, "check", (SW - 42) as f32, (y + 36) as f32, 15.0, th.text);
                }
                let id = format!("oobe_lang:{}", i);
                p.register_button(16, y, CARD_W, 72, &id);
            }
            dots(p, 290, 3, 1);
            primary_button(p, 708, "পরবর্তী", "oobe_next");
        }
        _ => {
            text(p, 24, 60, 27.0, "পিন সেট করুন", th.text, true);
            text_center(
                p,
                SW / 2,
                118,
                13.5,
                "আপনার ফোন সুরক্ষিত রাখতে একটি পিন দিন",
                th.med,
                false,
            );
            let filled = state.oobe_pin.chars().count().min(4);
            for i in 0..4 {
                let cx = SW / 2 - 33 + i as i16 * 22;
                if i < filled {
                    disc(
                        p,
                        cx as f32,
                        160.0,
                        5.5,
                        if p.palette.is_dark() {
                            0xD9C6FF
                        } else {
                            0xB79BFF
                        },
                    );
                } else {
                    circle(p, cx as f32, 160.0, 5.0, 1.6, th.dim);
                }
            }
            let keys = ["১", "২", "৩", "৪", "৫", "৬", "৭", "৮", "৯", "*", "০", "#"];
            circular_keypad(p, 200, &keys, "oobepin");
            dots(p, 470, 3, 2);
            primary_button(p, 708, "সম্পন্ন", "oobe_done");
        }
    }
}

/// Page indicator used by the OOBE: `count` dots, `active` stretched.
fn dots(p: &mut FramePainter, y: i16, count: usize, active: usize) {
    let th = tp(p);
    let total = count as i16 * 10 + (count as i16 - 1) * 12 + 22;
    let mut x = SW / 2 - total / 2;
    for i in 0..count {
        if i == active {
            rr(p, x, y, 32, 10, 5, th.accent);
            x += 32 + 12;
        } else {
            disc(p, (x + 5) as f32, (y + 5) as f32, 5.0, th.tile);
            x += 10 + 12;
        }
    }
}

// ─── Settings root ──────────────────────────────────────────────────────────
/// Row model shared by the scrollable settings list.
struct SettingRow {
    icon: &'static str,
    title: &'static str,
    sub: &'static str,
    id: &'static str,
}

const SETTINGS_ROWS: [SettingRow; 11] = [
    SettingRow {
        icon: "globe",
        title: "নেটওয়ার্ক",
        sub: "ওয়াই-ফাই, ভিপিএন",
        id: "set:wifi",
    },
    SettingRow {
        icon: "bluetooth",
        title: "ব্লুটুথ",
        sub: "সংযুক্ত ডিভাইস",
        id: "set:bluetooth",
    },
    SettingRow {
        icon: "sliders",
        title: "ডিসপ্লে",
        sub: "থিম, উজ্জ্বলতা",
        id: "set:display",
    },
    SettingRow {
        icon: "music",
        title: "শব্দ",
        sub: "রিংটোন, ভলিউম",
        id: "set:sound",
    },
    SettingRow {
        icon: "keypad",
        title: "নিরাপত্তা",
        sub: "পিন, অনুমতি",
        id: "set:security",
    },
    SettingRow {
        icon: "battery",
        title: "ব্যাটারি",
        sub: "ব্যবহার, সাশ্রয়",
        id: "set:battery",
    },
    SettingRow {
        icon: "folder",
        title: "স্টোরেজ ও ব্যাকআপ",
        sub: "/data",
        id: "set:storage",
    },
    SettingRow {
        icon: "search",
        title: "ভাষা ও কিবোর্ড",
        sub: "বাংলা",
        id: "set:language",
    },
    SettingRow {
        icon: "tv",
        title: "অ্যাক্সেসিবিলিটি",
        sub: "লেখা, কন্ট্রাস্ট",
        id: "set:accessibility",
    },
    SettingRow {
        icon: "download",
        title: "সিস্টেম আপডেট",
        sub: "সংস্করণ ১.৭.০",
        id: "set:update",
    },
    SettingRow {
        icon: "shield",
        title: "অনুরণ সম্পর্কে",
        sub: "সংস্করণ ও লাইসেন্স",
        id: "set:about",
    },
];

pub const SETTINGS_CARD_TOP: i16 = 130;
pub const SETTINGS_CARD_H: i16 = 660;
const SETTINGS_ROW_H: i16 = 72;
const SETTINGS_FIRST: i16 = 146;

/// Maximum scroll for the settings list (0 when everything fits).
pub fn settings_max_scroll() -> i16 {
    let content = SETTINGS_FIRST + SETTINGS_ROWS.len() as i16 * SETTINGS_ROW_H + 10;
    (content - (SETTINGS_CARD_TOP + SETTINGS_CARD_H)).max(0)
}

pub fn render_app_settings(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);

    let bottom = SETTINGS_CARD_TOP + SETTINGS_CARD_H;
    let off = state.scroll_y.clamp(0, settings_max_scroll());

    card(p, MARGIN, SETTINGS_CARD_TOP, CARD_W, SETTINGS_CARD_H as u16);

    for (i, row) in SETTINGS_ROWS.iter().enumerate() {
        let y = SETTINGS_FIRST + i as i16 * SETTINGS_ROW_H - off;
        // Only rows that fit fully inside the card are painted; the card edge
        // acts as the clip, so no row bleeds into the title or the gesture bar.
        if y < SETTINGS_CARD_TOP + 2 || y + SETTINGS_ROW_H > bottom - 2 {
            continue;
        }
        icon_tile(p, 35, y + 16, row.icon);
        text(p, 85, y + 13, 15.5, row.title, th.text, true);
        text(p, 85, y + 38, 12.5, row.sub, th.med, false);
        icon(
            p,
            "chevron_r",
            (SW - 38) as f32,
            (y + 36) as f32,
            14.0,
            th.dim,
        );
        p.register_button(MARGIN, y, CARD_W, SETTINGS_ROW_H as u16, row.id);
    }

    screen_title(p, "সেটিংস", None);

    // Scroll affordance: only when there is more content below.
    let max_scroll = settings_max_scroll();
    if max_scroll > 0 {
        let track_x = SW - 7;
        let track_top = SETTINGS_CARD_TOP + 10;
        let track_h = (SETTINGS_CARD_H - 20) as u16;
        rr(p, track_x, track_top, 2, track_h, 1, th.track);
        let visible = (SETTINGS_CARD_H - 20) as f32 / (max_scroll + SETTINGS_CARD_H - 20) as f32;
        let thumb_h = ((track_h as f32) * visible).max(24.0) as u16;
        let t = if max_scroll > 0 {
            off as f32 / max_scroll as f32
        } else {
            0.0
        };
        let ty = track_top + ((track_h - thumb_h) as f32 * t) as i16;
        // 2px thumb, inset in the margin: a hairline, not a second border.
        rr(p, track_x, ty, 2, thumb_h, 1, th.dim);
    }
}

// ─── Settings: Wi-Fi ────────────────────────────────────────────────────────
pub fn render_settings_wifi(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "ওয়াই-ফাই", Some("back"));
    switch_card(p, 104, "ওয়াই-ফাই", state.wifi_enabled, "tg:wifi");

    card_full(p, 170, 216);
    let nets = [
        ("হোম নেটওয়ার্ক", "সংযুক্ত · সুরক্ষিত", true),
        ("প্রতিবেশী-নেট", "সুরক্ষিত", false),
        ("ক্যাফে-ফ্রি", "খোলা", false),
    ];
    for (i, (name, sub, connected)) in nets.iter().enumerate() {
        let y = 170 + i as i16 * 72;
        icon_tile(p, 35, y + 16, "globe");
        text(p, 85, y + 13, 15.0, name, th.text, true);
        text(p, 85, y + 38, 12.0, sub, th.med, false);
        if *connected {
            icon(p, "check", (SW - 38) as f32, (y + 36) as f32, 15.0, th.text);
        }
        let id = format!("wifi:{}", i);
        p.register_button(16, y, CARD_W, 72, &id);
    }
}

// ─── Settings: Bluetooth ────────────────────────────────────────────────────
pub fn render_settings_bluetooth(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "ব্লুটুথ", Some("back"));
    switch_card(p, 104, "ব্লুটুথ", state.bt_enabled, "tg:bt");

    card_full(p, 170, 144);
    for (i, (name, sub)) in [("ডিভাইস ক", "সংযুক্ত"), ("ডিভাইস খ", "জোড়া আছে")]
        .iter()
        .enumerate()
    {
        let y = 170 + i as i16 * 72;
        icon_tile(p, 35, y + 16, "bluetooth");
        text(p, 85, y + 13, 15.0, name, th.text, true);
        text(p, 85, y + 38, 12.0, sub, th.med, false);
        if i == 0 {
            icon(p, "check", (SW - 38) as f32, (y + 36) as f32, 15.0, th.text);
        }
        let id = format!("btdev:{}", i);
        p.register_button(16, y, CARD_W, 72, &id);
    }

    if state.bt_scanning {
        card_full(p, 326, 54);
        text(p, 34, 344, 13.0, "নতুন ডিভাইস খোঁজা হচ্ছে…", th.med, false);
    } else if let Some(found) = state.bt_found.first() {
        card_full(p, 326, 54);
        icon_tile(p, 35, 333, "bluetooth");
        text(p, 85, 344, 13.0, found, th.text, false);
        p.register_button(16, 326, CARD_W, 54, "bt_pair");
    }

    primary_button(p, 708, "নতুন ডিভাইস খুঁজুন", "bt_scan");
}

// ─── Settings: Display ──────────────────────────────────────────────────────
pub fn render_settings_display(p: &mut FramePainter, state: &SimState) {
    clear(p);
    screen_title(p, "ডিসপ্লে", Some("back"));
    theme_selector(p, 104, state.theme_mode as usize);
    slider_card(p, 268, "উজ্জ্বলতা", state.brightness_level, "sl:brightness");
    slider_card(p, 354, "লেখার আকার", state.font_size_pct, "sl:font");

    card_full(p, 438, 116);
    value_row(
        p,
        16,
        442,
        CARD_W,
        "রিফ্রেশ রেট",
        &format!("{} Hz", bn(state.refresh_hz)),
        "opt:refresh",
    );
    divider(p, 34, 498, CARD_W - 36);
    value_row(
        p,
        16,
        498,
        CARD_W,
        "স্ক্রিন বন্ধ হবে",
        &format!("{} সেকেন্ড", bn(state.screen_timeout)),
        "opt:timeout",
    );
}

// ─── Settings: Sound ────────────────────────────────────────────────────────
pub fn render_settings_sound(p: &mut FramePainter, state: &SimState) {
    clear(p);
    screen_title(p, "শব্দ", Some("back"));
    slider_card(p, 104, "রিংটোন", state.ring_vol, "sl:ring");
    slider_card(p, 190, "মিডিয়া", state.volume_level, "sl:media");
    slider_card(p, 276, "আ্যালার্ম", state.alarm_vol, "sl:alarm");
    switch_card(p, 366, "কস্পন", state.vibration_enabled, "tg:vibration");
    card_full(p, 430, 54);
    text(p, 34, 448, 15.0, "রিংটোন", tp(p).text, true);
    text_right(p, SW - 34, 449, 14.0, &state.ringtone, tp(p).med, false);
    p.register_button(16, 430, CARD_W, 54, "opt:ringtone");
}

// ─── Settings: Security ─────────────────────────────────────────────────────
pub fn render_settings_security(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "নিরাপত্তা", Some("back"));

    card_full(p, 104, 216);
    let timeout_str = format!("{} সেকেন্ড", bn(state.screen_timeout));
    let rows = [
        ("keypad", "পিন পরিবর্তন", "লক স্ক্রিনের পিন", "sec:pin"),
        ("sliders", "স্ক্রিন লক সময়", &timeout_str, "opt:timeout"),
        ("folder", "আ্যাপ অনুমতি", "ক্যামেরা, মাইক, ফাইল", "sec:perm"),
    ];
    for (i, (ic, title, sub, id)) in rows.iter().enumerate() {
        let y = 104 + i as i16 * 72;
        icon_tile(p, 35, y + 16, ic);
        text(p, 85, y + 13, 15.0, title, th.text, true);
        text(p, 85, y + 38, 12.0, sub, th.med, false);
        icon(
            p,
            "chevron_r",
            (SW - 38) as f32,
            (y + 36) as f32,
            14.0,
            th.dim,
        );
        p.register_button(16, y, CARD_W, 72, id);
    }

    switch_card(p, 336, "ডেটা এনক্রিপশন", state.encrypt_data, "tg:encrypt");
    switch_card(
        p,
        400,
        "লক স্ক্রিনে নোটিফিকেশন",
        state.lock_notifications,
        "tg:locknotif",
    );

    if state.perm_dialog {
        card_full(p, 480, 120);
        text(
            p,
            34,
            496,
            13.5,
            "আ্যাপ অনুমতি (SELinux + seccomp)",
            th.text,
            true,
        );
        text(
            p,
            34,
            522,
            12.0,
            "ক্যামেরা · মাইক · ফাইল — অনুমতি ছাড়া বন্ধ",
            th.med,
            false,
        );
        p.register_button(16, 480, CARD_W, 120, "sec:perm-close");
    }
}

// ─── Settings: Battery ──────────────────────────────────────────────────────
pub fn render_settings_battery(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "ব্যাটারি", Some("back"));

    card_full(p, 104, 170);
    let pct = format!("{}%", bn(state.battery_level));
    text_center(p, SW / 2, 132, 52.0, &pct, th.text, true);
    let sub = if state.battery_charging {
        "চার্জ হচ্ছে"
    } else {
        "চার্জ হচ্ছে না"
    };
    text_center(p, SW / 2, 214, 13.0, sub, th.med, false);

    let usage = [("ডিসপ্লে", 40u8), ("নেটওয়ার্ক", 20u8), ("আ্যাপ", 45u8)];
    for (i, (label, pct)) in usage.iter().enumerate() {
        slider_card(p, 290 + i as i16 * 82, label, *pct, "noop");
    }
    switch_card(p, 536, "ব্যাটারি সাশ্রয়", state.battery_saver, "tg:saver");
}

// ─── Settings: Storage ──────────────────────────────────────────────────────
pub fn render_settings_storage(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "স্টোরেজ", Some("back"));

    card_full(p, 104, 76);
    text(p, 34, 118, 13.5, "/data ব্যবহার", th.text, false);
    let (used, total) = state.storage_usage();
    let (apps, media, rest) = state.storage_breakdown();
    let ratio = if total > 0 {
        (used as f32 / total as f32).min(1.0)
    } else {
        0.0
    };
    let bx = 34;
    let bw = SW - 68;
    let filled = (bw as f32 * ratio) as i16;
    rr(p, bx, 148, bw as u16, 8, 4, th.track);
    if filled > 0 {
        let seg = |v: u64| -> i16 {
            if used == 0 {
                0
            } else {
                ((filled as f64) * (v as f64 / used as f64)).round() as i16
            }
        };
        let a = seg(apps);
        let m = seg(media);
        let r = (filled - a - m).max(0);
        rr(p, bx, 148, a.max(1) as u16, 8, 4, th.accent);
        rr(p, bx + a, 148, m.max(1) as u16, 8, 4, th.ok);
        rr(p, bx + a + m, 148, r.max(1) as u16, 8, 4, th.dim);
    }
    let used_mb = used as f64 / (1024.0 * 1024.0);
    text_right(
        p,
        SW - 34,
        162,
        11.5,
        &format!("{:.1} MB ব্যবহৃত", used_mb),
        th.med,
        false,
    );

    card_full(p, 196, 216);
    let rows = [
        ("folder", "আ্যাপ", "/data/app"),
        ("music", "মিডিয়া", "মিউজিক, ছবি"),
        ("note", "নোট ও যোগাযোগ", "/data"),
    ];
    for (i, (ic, title, sub)) in rows.iter().enumerate() {
        let y = 196 + i as i16 * 72;
        icon_tile(p, 35, y + 16, ic);
        text(p, 85, y + 13, 15.0, title, th.text, true);
        text(p, 85, y + 38, 12.0, sub, th.med, false);
        text_right(p, SW - 34, y + 26, 13.0, "—", th.med, false);
    }

    primary_button(p, 708, "ব্যাকআপ ও পুনরুদ্ধার", "set:backup");
}

// ─── Settings: Backup ───────────────────────────────────────────────────────
pub fn render_settings_backup(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "ব্যাকআপ", Some("back"));

    card_full(p, 104, 136);
    value_row(p, 16, 108, CARD_W, "শেষ ব্যাকআপ", &state.backup_last, "");
    divider(p, 34, 168, CARD_W - 36);
    value_row(p, 16, 168, CARD_W, "স্থান", "/data", "");
    let backup_fit = fit_text(p, &state.backup_status, 11.0, false, CARD_W as i16 - 36);
    text(p, 34, 196, 11.0, &backup_fit, th.med, false);

    switch_card(p, 252, "স্বয়ংক্রিয় ব্যাকআপ", state.auto_backup, "tg:autobackup");
    primary_button(p, 708, "এখনই ব্যাকআপ নিন", "backup_now");
}

// ─── Settings: Language & keyboard ──────────────────────────────────────────
pub fn render_settings_language(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "ভাষা ও কিবোর্ড", Some("back"));

    card_full(p, 104, 216);
    let rows = [
        (
            "globe",
            "ভাষা ও অঞ্চল",
            match state.locale_code.as_str() {
                "hi-IN" => "হিন্দি (ভারত · IST)",
                "en-IN" => "English (India · IST)",
                "en-US" => "English (Global · UTC)",
                _ => "বাংলা (ভারত/বাংলাদেশ · IST)",
            },
            "opt:lang",
        ),
        (
            "search",
            "কিবোর্ড লেআউট",
            &state.keyboard_layout,
            "opt:layout",
        ),
        (
            "search",
            "দ্বিতীয় কিবোর্ড",
            &state.secondary_keyboard,
            "opt:layout2",
        ),
    ];
    for (i, (ic, title, sub, id)) in rows.iter().enumerate() {
        let y = 104 + i as i16 * 72;
        icon_tile(p, 35, y + 16, ic);
        text(p, 85, y + 13, 15.0, title, th.text, true);
        text(p, 85, y + 38, 12.0, sub, th.med, false);
        icon(
            p,
            "chevron_r",
            (SW - 38) as f32,
            (y + 36) as f32,
            14.0,
            th.dim,
        );
        p.register_button(16, y, CARD_W, 72, id);
    }

    switch_card(
        p,
        336,
        "স্বয়ংক্রিয় সংশোধন",
        state.auto_correct,
        "tg:autocorrect",
    );
    switch_card(
        p,
        400,
        "শব্দ সাজেশন",
        state.word_suggestions,
        "tg:suggestions",
    );
}

// ─── Settings: Accessibility ────────────────────────────────────────────────
pub fn render_settings_accessibility(p: &mut FramePainter, state: &SimState) {
    clear(p);
    screen_title(p, "অ্যাক্সেসিবিলিটি", Some("back"));
    slider_card(p, 104, "লেখার আকার", state.font_size_pct, "sl:font");
    switch_card(p, 190, "উচ্চ কন্ট্রাস্ট", state.high_contrast, "tg:contrast");
    switch_card(p, 254, "স্ক্রিন রিডার", state.screen_reader, "tg:reader");
    // Screen-reader delivery state (static layout: this block always
    // occupies the same rows so control rects never shift between
    // paints). Shows the last announcement and whether nilsr actually
    // received it — "not spoken" when no daemon answered.
    let th = tp(p);
    match &state.sr_last_announce {
        Some(announce) => {
            let shown: String = announce.chars().take(34).collect();
            text(
                p,
                MARGIN + 18,
                316,
                12.0,
                &format!("শেষ ঘোষণা: {shown}"),
                th.dim,
                false,
            );
            let (msg, color) = if state.sr_delivered {
                ("nilsr-এ পৌঁছেছে", th.ok)
            } else {
                ("nilsr পাওয়া যায়নি — শোনানো হয়নি", th.warn)
            };
            text(p, MARGIN + 18, 334, 12.0, msg, color, false);
        }
        None => {
            text(
                p,
                MARGIN + 18,
                316,
                12.0,
                "কোনো ঘোষণা এখনো নেই",
                th.dim,
                false,
            );
        }
    }
    switch_card(
        p,
        356,
        "কস্পন প্রতিক্রিয়া",
        state.vibration_enabled,
        "tg:vibration",
    );
}

// ─── Settings: VPN ──────────────────────────────────────────────────────────
pub fn render_settings_vpn(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "ভিপিএন", Some("back"));
    switch_card(p, 104, "ভিপিএন", state.vpn_enabled, "tg:vpn");

    card_full(p, 170, 72);
    icon_tile(p, 35, 186, "keypad");
    text(p, 85, 183, 15.0, "প্রোফাইল", th.text, true);
    text(
        p,
        85,
        208,
        12.0,
        if state.vpn_profile.is_empty() {
            "যুক্ত নেই"
        } else {
            &state.vpn_profile
        },
        th.med,
        false,
    );
    icon(p, "chevron_r", (SW - 38) as f32, 206.0, 14.0, th.dim);
    p.register_button(16, 170, CARD_W, 72, "vpn:profile");

    primary_button(p, 708, "প্রোফাইল যোগ করুন", "vpn:add");
}

// ─── Settings: System update ────────────────────────────────────────────────
pub fn render_settings_update(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "সিস্টেম আপডেট", Some("back"));

    rr(p, 155, 118, 80, 80, 22, th.card);
    rrb(p, 155, 118, 80, 80, 22, th.border);
    text_center(p, SW / 2, 140, 40.0, "অ", th.icon, true);

    card_full(p, 218, 136);
    value_row(p, 16, 222, CARD_W, "বর্তমান সংস্করণ", "১.৭.০", "");
    divider(p, 34, 282, CARD_W - 36);
    value_row(p, 16, 282, CARD_W, "শেষ পরীক্ষা", &state.update_checked, "");

    let update_fit = fit_text(p, &state.update_status, 13.0, false, CARD_W as i16 - 16);
    text_center(p, SW / 2, 380, 13.0, &update_fit, th.med, false);
    primary_button(p, 708, "আপডেট খুঁজুন", "update:check");
}

// ─── Settings: About ────────────────────────────────────────────────────────
pub fn render_settings_about(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "অনুরণ সম্পর্কে", Some("back"));

    rr(p, 155, 120, 80, 80, 22, th.card);
    rrb(p, 155, 120, 80, 80, 22, th.border);
    text_center(p, SW / 2, 142, 40.0, "অ", th.icon, true);
    text_center(p, SW / 2, 218, 18.0, "অনুরণ ওএস", th.text, true);

    card_full(p, 258, 300);
    let rows = [
        ("সংস্করণ", "১.৭.০"),
        ("বিল্ড", "sim-x86_64-2026.10"),
        ("কার্নেল", "Linux LTS ৬.৬"),
        ("লাইসেন্স", "AGPL-3.0"),
        (
            "ডিভাইসের নাম",
            if state.user_name.is_empty() {
                "Onuron"
            } else {
                &state.user_name
            },
        ),
    ];
    for (i, (k, v)) in rows.iter().enumerate() {
        let y = 258 + i as i16 * 58;
        text(p, 34, y + 18, 13.5, k, th.text, false);
        let v_fit = fit_text(p, v, 13.0, false, CARD_W as i16 - 140);
        text_right(p, SW - 34, y + 18, 13.0, &v_fit, th.med, false);
    }
}

// ─── App drawer ─────────────────────────────────────────────────────────────
/// Full application list. The designed home grid holds twelve tiles; the drawer
/// is where the remaining native apps (camera, music) are reachable.
pub fn render_app_drawer(p: &mut FramePainter, _state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "সব আ্যাপ", Some("back"));
    for (i, a) in ALL_APPS.iter().enumerate() {
        let col = (i % 4) as i16;
        let row = (i / 4) as i16;
        let id = format!("app:{}", a.id);
        app_tile(p, grid_x(col), 110 + row * 104, a.icon, a.label, &id);
    }
    let _ = th;
}
