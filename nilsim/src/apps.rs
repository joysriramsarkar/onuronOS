// nilsim/src/apps.rs — OnuronOS native applications, built on the design system.
//
// Layouts follow the reference art (780x1592 = 2x this 390x796 canvas).
// Terminal and Memories are intentionally absent: they keep their original
// renderers in main.rs / memories.rs.

use super::screens::{self, NATIVE_APPS};
use super::ui::*;
use super::*;

fn bn(n: impl ToString) -> String {
    to_bengali_digits(&n.to_string())
}

fn clear(p: &mut FramePainter) {
    let th = tp(p);
    p.fill_rect(0, 0, SW as u16, SH as u16, th.bg);
    ambient_glow(p);
}

fn ime_switcher_pill(p: &mut FramePainter, state: &SimState, y: i16) -> i16 {
    let th = tp(p);
    let label = state.ime_lang_label();
    let active = state.sim_ime_lang > 0;
    let tw = text_w(p, 11.5, label, true);
    let w = (tw + 30).max(56) as u16;
    let h = 28u16;
    let x = SW - MARGIN - w as i16;
    rr(p, x, y, w, h, 14, if active { th.accent } else { th.tile });
    if !active {
        rrb(p, x, y, w, h, 14, th.border);
    }
    let fg = if active { th.on_accent } else { th.text };
    disc(
        p,
        (x + 12) as f32,
        (y + 14) as f32,
        3.0,
        if active { th.on_accent } else { th.accent },
    );
    text(p, x + 20, y + 7, 11.5, label, fg, true);
    p.register_button(x, y, w, h, "ime:cycle");
    w as i16
}

fn kbd_toggle_pill(p: &mut FramePainter, state: &SimState, x: i16, y: i16) {
    let th = tp(p);
    let label = "কীবোর্ড";
    let active = state.show_touch_kbd;
    let tw = text_w(p, 11.5, label, true);
    let w = (tw + 40).max(88) as u16;
    let h = 28u16;
    rr(p, x, y, w, h, 14, if active { th.accent } else { th.tile });
    if !active {
        rrb(p, x, y, w, h, 14, th.border);
    }
    let fg = if active { th.on_accent } else { th.text };
    icon(
        p,
        "keyboard",
        (x + 16) as f32,
        (y + 14) as f32,
        14.0,
        if active { th.on_accent } else { th.accent },
    );
    text(p, x + 28, y + 7, 11.5, label, fg, true);
    p.register_button(x, y, w, h, "kbd:toggle");
}

fn kbd_toggle_pill_w(p: &FramePainter) -> i16 {
    let tw = text_w(p, 11.5, "কীবোর্ড", true);
    (tw + 40).max(88)
}

fn compact_action_button(p: &mut FramePainter, x: i16, y: i16, w: u16, label: &str, id: &str) {
    let th = tp(p);
    let h = 38u16;
    rr(p, x, y, w, h, 14, th.accent);
    text_center(p, x + w as i16 / 2, y + 10, 13.5, label, th.on_accent, true);
    p.register_button(x, y, w, h, id);
}

struct InputCardSpec<'a> {
    y: i16,
    value: &'a str,
    placeholder: &'a str,
    size: f32,
    bold: bool,
    focused: bool,
    show_caret: bool,
    id: &'a str,
}

fn focus_input_card(p: &mut FramePainter, spec: InputCardSpec<'_>) {
    let th = tp(p);
    rr(p, MARGIN, spec.y, CARD_W, 44, CARD_R, th.card);
    rrb(
        p,
        MARGIN,
        spec.y,
        CARD_W,
        44,
        CARD_R,
        if spec.focused { th.accent } else { th.border },
    );
    let text_x = MARGIN + 18;
    let text_y = spec.y + 13;
    let max_w = CARD_W as i16 - 44;
    let caret_h = (spec.size as u16 + 3).max(16);
    if spec.value.is_empty() {
        let ph = fit_text(p, spec.placeholder, spec.size, spec.bold, max_w);
        text(p, text_x, text_y, spec.size, &ph, th.dim, spec.bold);
        if spec.focused && spec.show_caret {
            p.fill_rect(text_x - 4, text_y + 1, 2, caret_h, th.accent);
        }
    } else {
        let fitted = fit_text(p, spec.value, spec.size, spec.bold, max_w);
        let end_x = text(p, text_x, text_y, spec.size, &fitted, th.text, spec.bold);
        if spec.focused && spec.show_caret {
            let caret_x = (end_x + 1).min(MARGIN + CARD_W as i16 - 14);
            p.fill_rect(caret_x, text_y + 1, 2, caret_h, th.accent);
        }
    }
    p.register_button(MARGIN, spec.y, CARD_W, 44, spec.id);
}

struct MultilineCardSpec<'a> {
    y: i16,
    h: u16,
    value: &'a str,
    placeholder: &'a str,
    size: f32,
    focused: bool,
    show_caret: bool,
    cursor_pos: Option<usize>,
    ime_label: &'a str,
    id: &'a str,
}

fn focus_multiline_card(p: &mut FramePainter, spec: MultilineCardSpec<'_>) {
    let th = tp(p);
    rr(p, MARGIN, spec.y, CARD_W, spec.h, CARD_R, th.card);
    rrb(
        p,
        MARGIN,
        spec.y,
        CARD_W,
        spec.h,
        CARD_R,
        if spec.focused { th.accent } else { th.border },
    );

    let text_x = MARGIN + 18;
    let max_w = CARD_W as i16 - 36;
    let line_h = 21i16;
    let footer_h = 30i16;
    let max_lines = (((spec.h as i16 - 16 - footer_h).max(line_h)) / line_h) as usize;

    let caret_h = (spec.size as u16 + 3).max(16);
    if spec.value.is_empty() {
        let ly = spec.y + 16;
        let ph = fit_text(p, spec.placeholder, spec.size, false, max_w);
        text(p, text_x, ly, spec.size, &ph, th.dim, false);
        if spec.focused && spec.show_caret {
            p.fill_rect(text_x - 4, ly + 1, 2, caret_h, th.accent);
        }
    } else {
        let spans = wrap_text_spans(p, spec.value, spec.size, false, max_w);
        let char_len = spec.value.chars().count();
        let cursor = spec.cursor_pos.unwrap_or(char_len).min(char_len);

        let mut caret_line = spans.len().saturating_sub(1);
        for (idx, (_, start, end)) in spans.iter().enumerate() {
            if cursor <= *end && cursor >= *start {
                caret_line = idx;
                if idx + 1 < spans.len() && spans[idx + 1].1 == cursor && cursor == *end {
                    continue;
                }
                break;
            }
        }

        let win_start = if spans.len() > max_lines && caret_line >= max_lines {
            (caret_line + 1 - max_lines).min(spans.len() - max_lines)
        } else {
            0
        };

        for (vis_i, (line, start, _)) in spans.iter().enumerate().skip(win_start).take(max_lines) {
            let ly = spec.y + 16 + ((vis_i - win_start) as i16) * line_h;
            text(p, text_x, ly, spec.size, line, th.text, false);
            if spec.focused && spec.show_caret && vis_i == caret_line {
                let col = cursor.saturating_sub(*start);
                let cx = if col == 0 {
                    text_x - 4
                } else {
                    let prefix: String = line.chars().take(col).collect();
                    (text_x + text_w(p, spec.size, &prefix, false) + 1)
                        .min(MARGIN + CARD_W as i16 - 14)
                };
                p.fill_rect(cx, ly + 1, 2, caret_h, th.accent);
            }
        }
    }

    let fy = spec.y + spec.h as i16 - 24;
    text(
        p,
        text_x,
        fy,
        11.0,
        &format!("কীবোর্ড: {}", spec.ime_label),
        th.dim,
        false,
    );
    text_right(
        p,
        SW - MARGIN - 18,
        fy,
        11.0,
        &format!("{} অক্ষর", bn(spec.value.chars().count())),
        th.dim,
        false,
    );
    p.register_button(MARGIN, spec.y, CARD_W, spec.h, spec.id);
}

// ─── Phone ──────────────────────────────────────────────────────────────────
pub fn render_app_phone(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "ফোন", None);

    let tabs = ["ডায়াল", "পরিচিতি", "ইতিহাস"];
    let mut x = 16;
    for (i, label) in tabs.iter().enumerate() {
        let id = format!("phone:tab{}", i);
        x += chip(p, x, 122, label, state.phone_tab == i, &id) + 8;
    }

    // Recents / contacts / history slice. The card is clipped by the dialled
    // number area exactly like the reference art.
    card_full(p, 170, 136);
    let items: Vec<(String, String)> = match state.phone_tab {
        1 => state
            .phone_contacts
            .iter()
            .map(|c| (c.2.clone(), format!("{} · {}", c.3, c.4)))
            .collect(),
        2 => state
            .phone_recent
            .iter()
            .map(|(n, t, missed)| {
                (
                    n.clone(),
                    if *missed {
                        format!("মিসড কল · {}", t)
                    } else {
                        format!("কল · {}", t)
                    },
                )
            })
            .collect(),
        _ => state
            .phone_recent
            .iter()
            .map(|(n, t, missed)| {
                (
                    n.clone(),
                    if *missed {
                        format!("মিসড কল · {}", t)
                    } else {
                        format!("কল · {}", t)
                    },
                )
            })
            .collect(),
    };
    if items.is_empty() {
        text_center(p, SW / 2, 228, 13.0, "কোনো এন্ট্রি নেই", th.dim, false);
    }
    for (i, (name, sub)) in items.iter().take(2).enumerate() {
        let y = 170 + i as i16 * 60;
        icon_tile(p, 35, y + 10, "phone");
        text(p, 85, y + 8, 14.0, name, th.text, true);
        text(p, 85, y + 31, 11.5, sub, th.med, false);
        let id = format!("phone:call{}", i);
        p.register_button(16, y, CARD_W, 60, &id);
    }

    // Dialled number.
    let number = if state.dial_number.is_empty() {
        "—".to_string()
    } else {
        bn(&state.dial_number)
    };
    text_center(p, SW / 2, 330, 21.0, &number, th.text, true);

    let keys = ["১", "২", "৩", "৪", "৫", "৬", "৭", "৮", "৯", "*", "০", "#"];
    circular_keypad(p, 380, &keys, "dial");

    // Call button.
    disc(p, (SW / 2) as f32, 700.0, 34.0, 0x2FBF71);
    icon(p, "phone", (SW / 2) as f32, 700.0, 26.0, 0x08301C);
    p.register_button(SW / 2 - 34, 666, 68, 68, "phone:call");
}

// ─── Messages ───────────────────────────────────────────────────────────────
pub fn render_app_messages(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);

    if state.sms_composing {
        let show_caret = (state.term_cursor_ticks / 25).is_multiple_of(2);
        screen_title(p, "নতুন বার্তা", Some("back"));
        ime_switcher_pill(p, state, 62);
        focus_input_card(
            p,
            InputCardSpec {
                y: 104,
                value: &state.sms_input_to,
                placeholder: "প্রাপক",
                size: 13.0,
                bold: false,
                focused: state.sms_focus_to,
                show_caret,
                id: "sms:focus_to",
            },
        );

        let quick_contacts = ["মা", "অর্জুন", "নীলহেল্প", "১১২"];
        let mut qx = MARGIN;
        let mut qy = 158i16;
        for label in quick_contacts {
            let active = state.sms_input_to == label;
            let cw = text_w(p, 13.5, label, active) + 32;
            if qx > MARGIN && qx + cw > SW - MARGIN {
                qx = MARGIN;
                qy += 40;
            }
            let id = format!("sms:quick:{}", label);
            qx += chip(p, qx, qy, label, active, &id) + 8;
        }

        let body_y = qy + 44;
        let body_h = if state.show_touch_kbd { 185u16 } else { 210u16 };
        focus_multiline_card(
            p,
            MultilineCardSpec {
                y: body_y,
                h: body_h,
                value: &state.sms_input_body,
                placeholder: "বার্তা লিখুন…",
                size: 13.5,
                focused: !state.sms_focus_to,
                show_caret,
                cursor_pos: None,
                ime_label: state.ime_lang_label(),
                id: "sms:focus_body",
            },
        );
        let row_y = body_y + body_h as i16 + 10;
        kbd_toggle_pill(p, state, MARGIN, row_y);
        if state.show_touch_kbd {
            compact_action_button(p, SW - MARGIN - 124, row_y - 5, 124, "পাঠান", "sms:send");
            render_touch_keyboard(p, state);
        } else {
            primary_button(p, 708, "পাঠান", "sms:send");
        }
        return;
    }

    screen_title(p, "বার্তা", None);
    let msg_ph = if !state.search_query.is_empty() {
        state.search_query.as_str()
    } else if state.search_focused {
        "টাইপ করুন…"
    } else {
        "থ্রেড খুঁজুন"
    };
    if !state.search_query.is_empty() {
        p.register_button(SW - 54, 108, 36, 36, "search:clear");
    }
    search_box(p, 104, msg_ph, "search:focus");
    if !state.search_query.is_empty() {
        text_center(p, SW - 36, 117, 13.0, "×", th.med, true);
    }

    let threads = visible_sms_threads(state);
    card_full(p, 160, 360);
    for (row_idx, (orig_idx, (name, preview, time))) in threads.iter().enumerate() {
        let y = 160 + row_idx as i16 * 72;
        icon_tile(p, 35, y + 16, "chat");
        let time_w = text_w(p, 11.5, time, false);
        let name_fit = fit_text(p, name, 15.0, true, (SW - 64 - time_w - 85).max(60));
        let preview_fit = fit_text(p, preview, 12.0, false, SW - 34 - 85);
        text(p, 85, y + 13, 15.0, &name_fit, th.text, true);
        text(p, 85, y + 38, 12.0, &preview_fit, th.med, false);
        text_right(p, SW - 56, y + 15, 11.5, time, th.med, false);
        // Delete pill registered before the row button so hit-testing wins.
        rr(p, SW - 46, y + 10, 22, 22, 11, th.tile);
        icon(p, "close", (SW - 35) as f32, (y + 21) as f32, 11.0, th.med);
        p.register_button(SW - 50, y + 6, 30, 30, &format!("sms:del:{}", orig_idx));
        let id = format!("sms:thread{}", orig_idx);
        p.register_button(16, y, CARD_W, 72, &id);
    }
    if threads.is_empty() {
        text_center(p, SW / 2, 320, 13.0, "কোনো বার্তা নেই", th.dim, false);
    }

    if state.show_touch_kbd {
        render_touch_keyboard(p, state);
    } else {
        fab(p, "নতুন বার্তা", "sms:new");
    }
}

// ─── Files ──────────────────────────────────────────────────────────────────
pub fn render_app_files(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "ফাইল", None);
    text(p, 24, 112, 13.0, &state.current_path, th.med, false);

    let roots = ["/data", "/etc", "/tmp", "/data/app"];
    let mut x = 16;
    for r in roots.iter() {
        let id = format!("files:cd{}", r);
        x += chip(p, x, 140, r, state.current_path == *r, &id) + 8;
    }

    let entries = state.fs_list();
    let card_h = 512i16;
    card_full(p, 196, card_h as u16);
    let max_scroll = ((entries.len() as i16) * 72 - card_h + 8).max(0);
    let off = state.scroll_y.clamp(0, max_scroll);
    for (i, (name, meta, is_dir)) in entries.iter().enumerate() {
        let y = 196 + i as i16 * 72 - off;
        if y < 196 || y + 70 > 196 + card_h {
            continue;
        }
        icon_tile(p, 35, y + 16, if *is_dir { "folder" } else { "file" });
        let fname_fit = fit_text(p, name, 14.5, true, SW - 95 - 85);
        let fmeta_fit = fit_text(p, meta, 11.5, false, SW - 95 - 85);
        text(p, 85, y + 13, 14.5, &fname_fit, th.text, true);
        text(p, 85, y + 38, 11.5, &fmeta_fit, th.med, false);
        text_right(
            p,
            SW - 34,
            y + 26,
            11.5,
            if *is_dir {
                "ফোল্ডার"
            } else {
                "ফাইল"
            },
            th.med,
            false,
        );
        let id = format!("files:open{}", i);
        p.register_button(16, y, CARD_W, 72, &id);
    }
}

// ─── Notes ──────────────────────────────────────────────────────────────────
pub fn render_app_notes(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);

    if state.notes_editing {
        let show_caret = (state.term_cursor_ticks / 25).is_multiple_of(2);
        screen_title(p, "নোট সম্পাদনা", Some("note:cancel"));
        ime_switcher_pill(p, state, 62);
        focus_input_card(
            p,
            InputCardSpec {
                y: 104,
                value: &state.notes_edit_title,
                placeholder: "শিরোনাম",
                size: 14.0,
                bold: true,
                focused: state.notes_editing_title,
                show_caret,
                id: "note:focus_title",
            },
        );
        let body_h = if state.show_touch_kbd { 256 } else { 340 };
        focus_multiline_card(
            p,
            MultilineCardSpec {
                y: 160,
                h: body_h,
                value: &state.notes_edit_content,
                placeholder: "নোট লিখুন…",
                size: 13.0,
                focused: !state.notes_editing_title,
                show_caret,
                cursor_pos: Some(state.notes_cursor_pos),
                ime_label: state.ime_lang_label(),
                id: "note:focus_body",
            },
        );
        if state.show_touch_kbd {
            kbd_toggle_pill(p, state, MARGIN, 430);
            compact_action_button(p, SW - MARGIN - 128, 425, 128, "সংরক্ষণ", "note:save");
            render_touch_keyboard(p, state);
        } else {
            kbd_toggle_pill(p, state, MARGIN, 512);
            primary_button(p, 708, "সংরক্ষণ", "note:save");
        }
        return;
    }

    screen_title(p, "নোট", None);
    let note_ph = if !state.search_query.is_empty() {
        state.search_query.as_str()
    } else if state.search_focused {
        "টাইপ করুন…"
    } else {
        "নোট খুঁজুন"
    };
    if !state.search_query.is_empty() {
        p.register_button(SW - 54, 108, 36, 36, "search:clear");
    }
    search_box(p, 104, note_ph, "search:focus");
    if !state.search_query.is_empty() {
        text_center(p, SW - 36, 117, 13.0, "×", th.med, true);
    }

    let filters = ["সব", "কাজ", "ব্যক্তিগত", "জরুরি"];
    let mut x = 16;
    for (i, f) in filters.iter().enumerate() {
        let id = format!("notes:filter{}", i);
        x += chip(p, x, 158, f, state.notes_filter == i, &id) + 8;
    }

    let visible = visible_notes(state);
    let rows = visible.len() as i16;
    let max_scroll = (208 + rows * 100 - 700).max(0);
    let off = state.scroll_y.clamp(0, max_scroll);
    let mut y = 208 - off;
    for n in visible.iter() {
        if y < 208 || y + 90 > 720 {
            y += 100;
            continue;
        }
        card_full(p, y, 90);
        let (label, color) = match n.category.as_str() {
            "জরুরি" => ("উচ্চ", th.warn),
            "কাজ" => ("মাঝারি", th.warn),
            _ => ("নিম্ন", th.warn),
        };
        let label_w = text_w(p, 11.5, label, false);
        let title_fit = fit_text(p, &n.title, 14.5, true, (SW - 64 - label_w - 34).max(60));
        let first_line = n.content.lines().next().unwrap_or("");
        let body_fit = fit_text(p, first_line, 12.0, false, CARD_W as i16 - 36);
        text(p, 34, y + 12, 14.5, &title_fit, th.text, true);
        text(p, 34, y + 40, 12.0, &body_fit, th.med, false);
        text_right(p, SW - 56, y + 13, 11.5, label, color, false);
        // Delete pill registered before the row card so hit-testing wins.
        rr(p, SW - 46, y + 8, 22, 22, 11, th.tile);
        icon(p, "close", (SW - 35) as f32, (y + 19) as f32, 11.0, th.med);
        p.register_button(SW - 50, y + 4, 30, 30, &format!("note:del:{}", n.id));
        let id = format!("note:open{}", n.id);
        p.register_button(16, y, CARD_W, 90, &id);
        y += 100;
    }
    if visible.is_empty() {
        text_center(p, SW / 2, 260, 13.0, "কোনো নোট নেই", th.dim, false);
    }

    if state.show_touch_kbd {
        render_touch_keyboard(p, state);
    } else {
        fab(p, "নতুন নোট", "note:new");
    }
}

// ─── Calculator ─────────────────────────────────────────────────────────────
pub fn render_app_calculator(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);

    let expr = if state.calc_expr == "০" || state.calc_expr == "0" {
        ""
    } else {
        &state.calc_expr
    };
    let result = if state.calc_result.is_empty() {
        "০"
    } else {
        &state.calc_result
    };
    screen_title(p, "ক্যালকুলেটর", None);
    // The rule is the shelf the display sits on; the keys start below it.
    p.fill_rect(22, 228, 346, 1, th.border);
    if !expr.is_empty() {
        text_right(p, SW - 24, 236, 14.0, expr, th.dim, false);
    }
    text_right(p, SW - 24, 256, 52.0, result, th.text, true);

    let fns = ["sin", "cos", "√", "π"];
    let fw = 76u16;
    let gap = 12i16;
    // Keep the logarithm/trigonometry row attached to the keypad instead of
    // leaving a large dead gap in the middle of the calculator.
    for (i, f) in fns.iter().enumerate() {
        let x = 20 + i as i16 * (fw as i16 + gap);
        rr(p, x, 340, fw, 32, 12, th.card);
        rrb(p, x, 340, fw, 32, 12, th.border);
        text_center(p, x + fw as i16 / 2, 349, 13.5, f, th.med, false);
        let id = format!("calc:fn{}", i);
        p.register_button(x, 340, fw, 32, &id);
    }

    let rows: [[&str; 4]; 5] = [
        ["AC", "(", ")", "÷"],
        ["৭", "৮", "৯", "×"],
        ["৪", "৫", "৬", "−"],
        ["১", "২", "৩", "+"],
        ["০", ".", "⌫", "="],
    ];
    let bw = 79u16;
    let bh = 60u16;
    let hgap = 10i16;
    let vgap = 8i16;
    let x0 = (SW - (4 * bw as i16 + 3 * hgap)) / 2;
    let y0 = 392i16;
    for (r, row) in rows.iter().enumerate() {
        for (c, label) in row.iter().enumerate() {
            let x = x0 + c as i16 * (bw as i16 + hgap);
            let y = y0 + r as i16 * (bh as i16 + vgap);
            let is_eq = *label == "=";
            let is_op = ["÷", "×", "−", "+"].contains(label);
            let fill = if is_eq {
                th.accent
            } else if is_op {
                th.tile
            } else {
                th.card
            };
            rr(p, x, y, bw, bh, 18, fill);
            if !is_eq && !is_op {
                rrb(p, x, y, bw, bh, 18, th.border);
            }
            let color = if is_eq { th.on_accent } else { th.text };
            if *label == "⌫" {
                // backspace tag: a labelled tag with an x, as in the reference
                let cx = (x + bw as i16 / 2) as f32;
                let cy = (y + bh as i16 / 2) as f32;
                let pts = [
                    (cx - 8.0, cy - 6.0),
                    (cx + 2.0, cy - 6.0),
                    (cx + 8.0, cy),
                    (cx + 2.0, cy + 6.0),
                    (cx - 8.0, cy + 6.0),
                    (cx - 8.0, cy - 6.0),
                ];
                stroke(p, &pts, 1.4, color);
                stroke(p, &[(cx - 3.0, cy - 2.5), (cx + 2.0, cy + 2.5)], 1.4, color);
                stroke(p, &[(cx + 2.0, cy - 2.5), (cx - 3.0, cy + 2.5)], 1.4, color);
            } else {
                text_center(p, x + bw as i16 / 2, y + 19, 20.0, label, color, true);
            }
            let id = format!("calc:key{}", label);
            p.register_button(x, y, bw, bh, &id);
        }
    }
}

// ─── Music ──────────────────────────────────────────────────────────────────
pub fn render_app_music(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "মিউজিক", None);

    card(p, 24, 112, 342, 248);
    // Cover art is absent in the simulator. Concentric hairlines are the same
    // resonance motif as the shell, so the empty cover reads as intentional
    // silence rather than a missing asset.
    for r in [38.0f32, 62.0, 86.0] {
        circle(p, (SW / 2) as f32, 236.0, r, 1.0, th.border);
    }
    icon(p, "music", (SW / 2) as f32, 236.0, 44.0, th.icon);

    let now_title = if state.media_live_title.is_empty() {
        state
            .tracks()
            .get(state.music_track_idx)
            .map(|(n, _)| n.clone())
            .unwrap_or_else(|| "আমার শোনার বাংলা".to_string())
    } else {
        state.media_live_title.clone()
    };
    let now_fit = fit_text(p, &now_title, 17.0, true, CARD_W as i16 - 24);
    text_center(p, SW / 2, 378, 17.0, &now_fit, th.text, true);
    text_center(p, SW / 2, 404, 12.5, "/data/music", th.med, false);

    let total = 342i16;
    rr(p, 24, 432, total as u16, 5, 3, th.track);
    let played = if state.music_playing {
        (state.media_progress_ticks as i16) % total
    } else {
        0
    };
    rr(p, 24, 432, played.max(6) as u16, 5, 3, th.accent);

    icon(p, "prev", (SW / 2 - 62) as f32, 500.0, 22.0, th.text);
    p.register_button(SW / 2 - 74, 474, 44, 44, "music:prev");
    disc(p, (SW / 2) as f32, 500.0, 32.0, th.accent);
    icon(
        p,
        if state.music_playing { "pause" } else { "play" },
        (SW / 2) as f32,
        500.0,
        22.0,
        th.on_accent,
    );
    p.register_button(SW / 2 - 32, 468, 64, 64, "music:toggle");
    icon(p, "next", (SW / 2 + 62) as f32, 500.0, 22.0, th.text);
    p.register_button(SW / 2 + 40, 474, 44, 44, "music:next");

    let tracks = state.tracks();
    card_full(p, 560, ((tracks.len().min(2) as u16) * 72).max(72));
    for (i, (title, dur)) in tracks.iter().take(2).enumerate() {
        let y = 560 + i as i16 * 72;
        icon_tile(p, 35, y + 16, "music");
        let title_fit = fit_text(p, title, 14.5, true, SW - 95 - 85);
        text(p, 85, y + 13, 14.5, &title_fit, th.text, true);
        text(p, 85, y + 38, 11.5, "অ্যালবাম", th.med, false);
        text_right(p, SW - 34, y + 26, 12.0, dur, th.med, false);
        let id = format!("music:track{}", i);
        p.register_button(16, y, CARD_W, 72, &id);
    }
}

// ─── Browser ────────────────────────────────────────────────────────────────
fn browser_open(state: &mut SimState, url: &str, title: &str) {
    state.browser_url = url.to_string();
    state.browser_url_input = url.to_string();
    state.browser_title = title.to_string();
    state.browser_is_editing_url = false;
    state.browser_page_open = true;
    state.browser_pending_nav = Some(url.to_string());
    state.browser_history.push(HistoryEntry {
        url: url.to_string(),
        title: title.to_string(),
        time_str: get_ist_date_str(),
    });
    if state.browser_history.len() > 40 {
        state.browser_history.remove(0);
    }
}

fn render_browser_omnibar_text(
    p: &mut FramePainter,
    state: &SimState,
    text_x: i16,
    text_y: i16,
    max_url_w: i16,
    show_caret: bool,
) {
    let th = tp(p);
    if state.browser_is_editing_url {
        let raw = &state.browser_url_input;
        if raw.is_empty() {
            let ph = fit_text(p, "ঠিকানা লিখুন বা খুঁজুন", 13.5, false, max_url_w);
            text(p, text_x, text_y, 13.5, &ph, th.dim, false);
            if show_caret {
                p.fill_rect(text_x - 4, text_y + 1, 2, 16, th.accent);
            }
        } else {
            let fitted = fit_text(p, raw, 13.5, false, max_url_w - 8);
            let end_x = text(p, text_x, text_y, 13.5, &fitted, th.text, false);
            if show_caret {
                let cx = (end_x + 1).min(text_x + max_url_w);
                p.fill_rect(cx, text_y + 1, 2, 16, th.accent);
            }
        }
    } else {
        let (addr, addr_color) = if state.browser_url.is_empty() {
            ("ঠিকানা লিখুন বা খুঁজুন", th.med)
        } else {
            (state.browser_url.as_str(), th.text)
        };
        let fitted = fit_text(p, addr, 13.5, false, max_url_w);
        text(p, text_x, text_y, 13.5, &fitted, addr_color, false);
    }
}

pub fn render_app_browser(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    let show_caret = (state.term_cursor_ticks / 25).is_multiple_of(2);

    if state.browser_page_open {
        // Mobile Chrome-style compact omnibar right below the status bar (y=40..82),
        // freeing full edge-to-edge vertical space for the WebView.
        rr(p, 10, 40, 370, 42, 21, th.card);
        rrb(
            p,
            10,
            40,
            370,
            42,
            21,
            if state.browser_is_editing_url {
                th.accent
            } else {
                th.border
            },
        );

        // Back is page history, not "leave the app"; the × on the right is the
        // way out. Dimmed chevrons say there is nowhere to go yet.
        icon(
            p,
            "chevron_l",
            28.0,
            61.0,
            14.0,
            if state.browser_can_back {
                th.text
            } else {
                th.med
            },
        );
        p.register_button(10, 40, 36, 42, "browser:back");

        let mut content_x = 44i16;
        if state.browser_can_forward {
            icon(p, "chevron_r", 62.0, 61.0, 13.0, th.text);
            p.register_button(46, 40, 34, 42, "browser:forward");
            content_x = 76;
        }

        if !state.browser_is_editing_url && state.browser_url.starts_with("https://") {
            icon(p, "lock", (content_x + 10) as f32, 61.0, 13.5, th.ok);
        } else {
            icon(p, "search", (content_x + 10) as f32, 61.0, 14.0, th.dim);
        }
        let text_x = content_x + 24;
        render_browser_omnibar_text(p, state, text_x, 53, 340 - text_x, show_caret);

        icon(p, "close", 361.0, 61.0, 13.0, th.med);
        p.register_button(342, 40, 38, 42, "browser:close");
        p.register_button(content_x, 40, (342 - content_x) as u16, 42, "browser:omni");

        // Loading is a real event from the engine, so the bar appears and
        // disappears with it rather than animating on a timer.
        if state.browser_loading {
            p.fill_rect(10, 83, 370, 2, th.accent);
        }

        // Edge-to-edge WebView frame (0, 88, 390, 622), or 392px tall when touch kbd is open.
        let panel_h = if state.show_touch_kbd { 392u16 } else { 622u16 };
        p.fill_rect(0, 88, SW as u16, panel_h, th.tile);
        p.fill_rect(0, 88, SW as u16, 1, th.border);
        p.fill_rect(0, 88 + panel_h as i16 - 1, SW as u16, 1, th.border);

        if state.browser_is_editing_url {
            let ime_w = ime_switcher_pill(p, state, 98);
            let kbd_w = kbd_toggle_pill_w(p);
            kbd_toggle_pill(p, state, SW - MARGIN - ime_w - 8 - kbd_w, 98);
        }

        let center_y = if state.show_touch_kbd { 250 } else { 320 };
        if let Some(reason) = &state.browser_webview_error {
            // No host view: say so loudly. An empty panel would read as a
            // blank page and hide a broken install.
            icon(
                p,
                "triangle",
                (SW / 2) as f32,
                (center_y - 34) as f32,
                34.0,
                th.dim,
            );
            text_center(
                p,
                SW / 2,
                center_y + 4,
                14.0,
                "এমবেডেড WebView2 চালু হয়নি",
                th.text,
                true,
            );
            let fitted = fit_text(p, reason, 11.0, false, 340);
            text_center(p, SW / 2, center_y + 28, 11.0, &fitted, th.med, false);
            text_center(
                p,
                SW / 2,
                center_y + 52,
                11.0,
                "ঠিকানা দেখা যায়, পৃষ্ঠা রেন্ডার করা যায় না।",
                th.dim,
                false,
            );
        } else {
            let bt = fit_text(p, &state.browser_title, 15.0, true, 340);
            let bu = fit_text(p, &state.browser_url, 12.0, false, 340);
            text_center(p, SW / 2, center_y, 15.0, &bt, th.text, true);
            text_center(p, SW / 2, center_y + 26, 12.0, &bu, th.med, false);
            text_center(
                p,
                SW / 2,
                center_y + 56,
                11.5,
                if state.browser_loading {
                    "পৃষ্ঠা রেন্ডার হচ্ছে…"
                } else {
                    ""
                },
                th.dim,
                false,
            );
        }

        if state.show_touch_kbd {
            render_touch_keyboard(p, state);
        } else {
            // Compact bottom bar cleanly at y=716..748 above the gesture bar.
            rr(p, 16, 716, CARD_W, 32, 14, th.card);
            rrb(p, 16, 716, CARD_W, 32, 14, th.border);
            let bookmarked = state.browser_is_bookmarked();
            let slots: [(&str, &str, bool); 4] = [
                ("chevron_l", "browser:back", !state.browser_can_back),
                ("chevron_r", "browser:forward", !state.browser_can_forward),
                ("rotate", "browser:reload", false),
                ("bookmark", "browser:save", false),
            ];
            for (i, (glyph, id, disabled)) in slots.iter().enumerate() {
                let cx = 58 + i as i16 * 84;
                let color = if *id == "browser:save" && bookmarked {
                    th.accent
                } else if *disabled {
                    th.dim
                } else {
                    th.text
                };
                icon(p, glyph, cx as f32, 732.0, 16.0, color);
                p.register_button(cx - 26, 714, 52, 36, id);
            }
        }
        return;
    }

    screen_title(p, "ব্রাউজার", None);
    if state.browser_is_editing_url {
        let ime_w = ime_switcher_pill(p, state, 62);
        let kbd_w = kbd_toggle_pill_w(p);
        kbd_toggle_pill(p, state, SW - MARGIN - ime_w - 8 - kbd_w, 62);
    }

    // Start-page address / search field
    rr(p, MARGIN, 104, CARD_W, 44, CARD_R, th.card);
    rrb(
        p,
        MARGIN,
        104,
        CARD_W,
        44,
        CARD_R,
        if state.browser_is_editing_url {
            th.accent
        } else {
            th.border
        },
    );
    icon(p, "search", 42.0, 126.0, 17.0, th.dim);
    render_browser_omnibar_text(p, state, 60, 117, CARD_W as i16 - 64, show_caret);
    p.register_button(16, 104, CARD_W, 44, "browser:omni");

    let shortcuts = [
        (
            "bookmark",
            "বুকমার্ক",
            "https://bn.m.wikipedia.org",
            "উইকিপিডিয়া",
        ),
        ("globe", "গুগল", "https://www.google.com", "Google"),
        ("note", "সংবাদ", "https://news.google.com", "সংবাদ"),
        ("globe", "মানচিত্র", "https://www.openstreetmap.org", "মানচিত্র"),
    ];
    for (i, (ic, label, _url, _title)) in shortcuts.iter().enumerate() {
        let x = 20 + i as i16 * 92;
        rr(p, x, 160, 59, 59, 18, th.card);
        rrb(p, x, 160, 59, 59, 18, th.border);
        icon(p, ic, (x + 30) as f32, 190.0, 24.0, th.icon);
        text_center(p, x + 30, 227, 11.0, label, th.text, false);
        let id = format!("browser:short{}", i);
        p.register_button(x, 160, 59, 78, &id);
    }

    section_label(p, 250, "ইতিহাস");
    let hist: Vec<(String, String)> = state
        .browser_history
        .iter()
        .rev()
        .take(3)
        .map(|h| (h.title.clone(), h.url.clone()))
        .collect();
    card_full(p, 276, (hist.len().max(1) as u16) * 72);
    if hist.is_empty() {
        text_center(p, SW / 2, 306, 12.5, "কোনো ইতিহাস নেই", th.dim, false);
    }
    for (i, (title, url)) in hist.iter().enumerate() {
        let y = 276 + i as i16 * 72;
        icon_tile(p, 35, y + 16, "globe");
        let ht = fit_text(p, title, 14.0, true, SW - 86 - 85);
        let hu = fit_text(p, url, 11.0, false, SW - 34 - 85);
        text(p, 85, y + 13, 14.0, &ht, th.text, true);
        text(p, 85, y + 38, 11.0, &hu, th.med, false);
        text_right(
            p,
            SW - 34,
            y + 15,
            11.0,
            if i == 0 { "আজ" } else { "গতকাল" },
            th.med,
            false,
        );
        let id = format!("browser:hist{}", i);
        p.register_button(16, y, CARD_W, 72, &id);
    }

    if state.show_touch_kbd {
        render_touch_keyboard(p, state);
    } else {
        // Bottom toolbar
        card(p, 16, 712, CARD_W, 20);
        icon(p, "chevron_r", 52.0, 722.0, 15.0, th.text);
        p.register_button(24, 706, 56, 36, "browser:start");
        icon(p, "plus", (SW / 2) as f32, 722.0, 16.0, th.text);
        p.register_button(SW / 2 - 28, 706, 56, 36, "browser:newtab");
        icon(p, "bookmark", (SW - 52) as f32, 722.0, 16.0, th.text);
        p.register_button(SW - 80, 706, 56, 36, "browser:save");
    }
}

// ─── Camera ─────────────────────────────────────────────────────────────────
pub fn render_app_camera(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);

    let vf = 0x05070D; // a camera preview is dark in both themes, by design
    rr(p, 16, 40, 358, 548, CARD_R, vf);
    rrb(p, 16, 40, 358, 548, CARD_R, th.border);
    // The desktop shell has no sensor: say so instead of faking a scene.
    icon(p, "camera", (SW / 2) as f32, 286.0, 44.0, th.border);
    text_center(p, SW / 2, 322, 12.0, "ক্যামেরা · সিমুলেটেড", th.dim, false);
    rr(p, SW / 2 - 24, 548, 48, 26, 13, 0x0D1220);
    text_center(p, SW / 2, 555, 12.0, &state.camera_zoom, th.med, false);

    let tabs = ["ছবি", "ভিডিও"];
    for (i, label) in tabs.iter().enumerate() {
        let x = SW / 2 - 70 + i as i16 * 78;
        text(
            p,
            x,
            610,
            14.0,
            label,
            if state.camera_mode == i {
                th.text
            } else {
                th.med
            },
            true,
        );
        let id = format!("camera:mode{}", i);
        p.register_button(x - 12, 600, 70, 30, &id);
    }

    disc(p, 52.0, 690.0, 22.0, th.card);
    circle(p, 52.0, 690.0, 22.0, 1.0, th.border);
    icon(p, "gallery", 52.0, 690.0, 18.0, th.text);
    p.register_button(28, 666, 48, 48, "camera:gallery");

    disc(p, (SW / 2) as f32, 690.0, 33.0, th.accent);
    disc(p, (SW / 2) as f32, 690.0, 26.0, 0xFFF9EC);
    p.register_button(SW / 2 - 33, 657, 66, 66, "camera:shutter");

    disc(p, (SW - 52) as f32, 690.0, 22.0, th.card);
    circle(p, (SW - 52) as f32, 690.0, 22.0, 1.0, th.border);
    icon(p, "rotate", (SW - 52) as f32, 690.0, 18.0, th.text);
    p.register_button(SW - 76, 666, 48, 48, "camera:switch");
}

// ─── SoftBus (HarmonyOS-style Super Device Hub) ─────────────────────────────
pub fn render_app_softbus(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "সুপার ডিভাইস", None);

    card_full(p, 100, 82);
    icon_tile(p, 32, 118, "triangle");
    text(p, 82, 114, 15.0, "এই ডিভাইস · Onuron", th.text, true);
    let handoff_fit = fit_text(p, &state.softbus_handoff_status, 11.5, false, SW - 32 - 82);
    text(p, 82, 138, 11.5, &handoff_fit, th.med, false);
    text(
        p,
        82,
        158,
        10.5,
        &format!(
            "নিকটবর্তী পিয়ার: {}টি · mDNS + QUIC TLS 1.3",
            bn(state.softbus_peers.len())
        ),
        th.dim,
        false,
    );

    let list_h = (state.softbus_peers.len() as u16 * 70).max(70);
    card_full(p, 194, list_h);
    for (i, (name, status)) in state.softbus_peers.iter().enumerate() {
        let y = 194 + i as i16 * 70;
        icon_tile(p, 32, y + 15, if i == 2 { "tv" } else { "triangle" });
        let pname_fit = fit_text(p, name, 14.0, true, SW - 108 - 82);
        text(p, 82, y + 12, 14.0, &pname_fit, th.text, true);
        text(
            p,
            82,
            y + 36,
            11.0,
            "ক্লিপবোর্ড · অডিও · টাস্ক হ্যান্ডঅফ",
            th.dim,
            false,
        );
        text_right(p, SW - 32, y + 25, 11.5, status, th.accent, true);
        let id = format!("softbus:peer{}", i);
        p.register_button(16, y, CARD_W, 70, &id);
    }

    let sw_y = 194 + list_h as i16 + 12;
    switch_card(
        p,
        sw_y,
        "ক্লিপবোর্ড সিঙ্ক (SoftBus)",
        state.clipboard_sync,
        "tg:clipboard",
    );

    // Quick task handoff button
    card_full(p, sw_y + 68, 54);
    text_center(
        p,
        SW / 2,
        sw_y + 86,
        13.5,
        "সক্রিয় টাস্ক ও মিউজিক হ্যান্ডঅফ",
        th.text,
        true,
    );
    p.register_button(16, sw_y + 68, CARD_W, 54, "softbus:handoff_music");

    fab(p, "ফাইল পাঠান", "softbus:send");
}

// ─── Indian & Global Services Hub (Atomic Services & Open Standards) ─────────
pub fn render_app_services(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "সেবা কেন্দ্র", Some("back"));

    // Card 1: UPI & Deep-Link Intent Router (NPCI Spec + RFC URIs)
    card_full(p, 98, 154);
    icon_tile(p, 32, 110, "shield");
    text(p, 82, 110, 14.5, "UPI ও ইন্টেন্ট রাউটার", th.text, true);
    text(
        p,
        82,
        130,
        11.0,
        "NPCI upi://pay · geo: · tel: · onuron://",
        th.dim,
        false,
    );
    let upi_fit = fit_text(p, &state.service_upi_uri, 10.5, false, CARD_W as i16 - 32);
    let status_fit = fit_text(
        p,
        &state.service_intent_status,
        11.0,
        true,
        CARD_W as i16 - 32,
    );
    text(p, 32, 158, 10.5, &upi_fit, th.med, false);
    text(p, 32, 178, 11.0, &status_fit, th.accent, true);

    let psp_label = if state.service_psp_registered {
        "PSP হ্যান্ডলার: যুক্ত"
    } else {
        "PSP হ্যান্ডলার: নেই"
    };
    let x1 = 28 + chip(p, 28, 208, "UPI যাচাই", false, "svc:upi_dispatch") + 8;
    let x2 =
        x1 + chip(
            p,
            x1,
            208,
            psp_label,
            state.service_psp_registered,
            "svc:toggle_psp",
        ) + 8;
    let _ = chip(p, x2, 208, "নোট/Geo", false, "svc:geo_test");

    // Card 2: Emergency & Public Safety (112 India / 911 Global / Sachet CAP 1.2)
    card_full(p, 262, 162);
    icon_tile(p, 32, 274, "phone");
    text(p, 82, 274, 14.5, "জরুরি সেবা (ভারত ও বিশ্ব)", th.text, true);
    text(
        p,
        82,
        294,
        11.0,
        "১১২ (ভারত ERSS) · ৯১১ (গ্লোবাল) · Sachet CAP",
        th.dim,
        false,
    );
    let cap_fit = fit_text(p, &state.alert_cap_summary, 10.5, false, CARD_W as i16 - 32);
    let cap_color = if state.alert_cap_summary.contains("CAP ১.২ (Ch") {
        th.accent
    } else {
        th.med
    };
    text(p, 32, 318, 10.5, &cap_fit, cap_color, false);
    let ex1 = 28 + chip(p, 28, 338, "ডায়াল ১১২", false, "svc:emergency_112") + 8;
    let _ = chip(p, ex1, 338, "ডায়াল ৯১১", false, "svc:emergency_911");
    let _ = chip(p, 28, 378, "Sachet CAP সতর্কতা যাচাই", false, "svc:cap_probe");

    // Card 3: NavIC (IRNSS) & Multi-GNSS Telemetry
    card_full(p, 434, 96);
    icon_tile(p, 32, 446, "globe");
    text(p, 82, 446, 14.5, "NavIC (IRNSS) ও GNSS", th.text, true);
    let navic_fit = fit_text(p, &state.navic_fix_summary, 11.0, false, CARD_W as i16 - 84);
    text(p, 82, 468, 11.0, &navic_fit, th.med, false);
    let _ = chip(
        p,
        28,
        490,
        "NMEA / NavIC ডিকোড পরীক্ষা",
        false,
        "svc:navic_probe",
    );

    // Card 4: Passkey (FIDO2 / Ed25519) & Indic IME Readiness
    card_full(p, 540, 142);
    icon_tile(p, 32, 552, "lock");
    text(
        p,
        82,
        552,
        14.5,
        "Passkey (Ed25519) ও বহুভাষা IME",
        th.text,
        true,
    );
    let pk_status = if state.passkey_enrolled {
        "সক্রিয়: upi.npci.org.in Passkey · বাংলা+হিন্দি IME"
    } else {
        "অবস্থা: Passkey নিবন্ধিত নয় · বাংলা+হিন্দি IME"
    };
    let pk_fit = fit_text(p, pk_status, 11.0, false, CARD_W as i16 - 84);
    text(p, 82, 574, 11.0, &pk_fit, th.med, false);
    let sig_text = if state.passkey_sig_preview.is_empty() {
        "SHA-256 চ্যালেঞ্জ স্বাক্ষর: নিষ্ক্রিয় [SIMULATED]"
    } else {
        state.passkey_sig_preview.as_str()
    };
    let sig_fit = fit_text(p, sig_text, 10.5, false, CARD_W as i16 - 32);
    text(
        p,
        32,
        604,
        10.5,
        &sig_fit,
        if state.passkey_sig_preview.is_empty() {
            th.dim
        } else {
            th.accent
        },
        false,
    );
    let _ = chip(
        p,
        28,
        632,
        if state.passkey_enrolled {
            "Passkey সক্রিয়"
        } else {
            "Passkey নিবন্ধন করুন"
        },
        state.passkey_enrolled,
        "svc:passkey_enroll",
    );

    ghost_button(p, 696, "হোমে ফিরুন", "gesture:home", false);
}

// ─── nilpkg ─────────────────────────────────────────────────────────────────
pub fn render_app_nilpkg(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "নীলপ্যাক", None);
    let pkg_ph = if !state.search_query.is_empty() {
        state.search_query.as_str()
    } else if state.search_focused {
        "টাইপ করুন…"
    } else {
        "প্যাকেজ খুঁজুন"
    };
    if !state.search_query.is_empty() {
        p.register_button(SW - 54, 108, 36, 36, "search:clear");
    }
    search_box(p, 104, pkg_ph, "search:focus");
    if !state.search_query.is_empty() {
        text_center(p, SW - 36, 117, 13.0, "×", th.med, true);
    }

    let filters = ["সব", "ইনস্টল করা", "আপডেট"];
    let mut x = 16;
    for (i, f) in filters.iter().enumerate() {
        let id = format!("nilpkg:filter{}", i);
        x += chip(p, x, 160, f, state.nilpkg_filter == i, &id) + 8;
    }

    let pq = state.search_query.to_lowercase();
    let pkgs: Vec<(String, String, String)> = state
        .package_list()
        .into_iter()
        .filter(|(name, meta, _)| {
            pq.is_empty() || name.to_lowercase().contains(&pq) || meta.to_lowercase().contains(&pq)
        })
        .collect();
    card_full(p, 206, (pkgs.len() as u16 * 72).min(288));
    for (i, (name, meta, action)) in pkgs.iter().take(4).enumerate() {
        let y = 206 + i as i16 * 72;
        icon_tile(p, 35, y + 16, "cube");
        let pkg_name = fit_text(p, name, 15.0, true, SW - 105 - 85);
        let pkg_meta = fit_text(p, meta, 11.5, false, SW - 105 - 85);
        text(p, 85, y + 13, 15.0, &pkg_name, th.text, true);
        text(p, 85, y + 38, 11.5, &pkg_meta, th.med, false);
        text_right(p, SW - 34, y + 26, 12.0, action, th.med, false);
        let id = format!("nilpkg:pkg{}", i);
        p.register_button(16, y, CARD_W, 72, &id);
    }
    if pkgs.is_empty() {
        text_center(p, SW / 2, 260, 13.0, "কোনো প্যাকেজ নেই", th.dim, false);
    }

    let cy = 206 + (pkgs.len() as i16 * 72).min(288) + 8;
    card_full(p, cy, 54);
    text(p, 34, cy + 18, 15.0, "প্রকাশকের কী", th.text, true);
    text_right(
        p,
        SW - 34,
        cy + 19,
        13.5,
        if state.publisher_verified {
            "যাচাই করা"
        } else {
            "যাচাই বাকি"
        },
        th.med,
        false,
    );
    p.register_button(16, cy, CARD_W, 54, "nilpkg:key");
}

// ─── Android compatibility ──────────────────────────────────────────────────
pub fn render_app_android(p: &mut FramePainter, state: &SimState) {
    let th = tp(p);
    clear(p);
    screen_title(p, "অ্যান্ড্রয়েড", None);

    if let Some(idx) = state.android_running_app {
        // Runtime view. The isolated WebView2 sandbox is positioned by the host
        // at (8,152)-(382,700); this header and panel frame it.
        let name = state
            .android_store_apps
            .get(idx)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| "অ্যান্ড্রয়েড আ্যাপ".to_string());
        card_full(p, 104, 44);
        icon(p, "tv", 42.0, 126.0, 17.0, th.icon);
        let header_name = fit_text(p, &name, 13.5, true, SW - 64 - 62);
        text(p, 62, 117, 13.5, &header_name, th.text, true);
        icon(p, "close", (SW - 34) as f32, 126.0, 14.0, th.med);
        p.register_button(SW - 56, 104, 44, 44, "android:close");

        let panel = th.tile;
        rr(p, 8, 152, 374, 548, 10, panel);
        rrb(p, 8, 152, 374, 548, 10, th.border);
        let center_name = fit_text(p, &name, 14.0, true, 340);
        text_center(p, SW / 2, 320, 14.0, &center_name, th.text, true);
        text_center(p, SW / 2, 346, 11.5, "বিচ্ছিন্ন স্যান্ডবক্সে চলছে", th.dim, false);
        return;
    }

    switch_card(
        p,
        104,
        "অ্যান্ড্রয়েড কম্প্যাটিবিলিটি",
        state.android_enabled,
        "tg:android",
    );

    let apps = state.android_installed_apps();
    let card_h = 300i16;
    card_full(p, 170, card_h as u16);
    let max_scroll = ((apps.len() as i16) * 72 - card_h + 8).max(0);
    let off = state.scroll_y.clamp(0, max_scroll);
    for (i, (name, _pkg)) in apps.iter().enumerate() {
        let y = 170 + i as i16 * 72 - off;
        if y < 170 || y + 70 > 170 + card_h {
            continue;
        }
        icon_tile(p, 35, y + 16, "tv");
        let app_fit = fit_text(p, name, 15.0, true, SW - 90 - 85);
        text(p, 85, y + 13, 15.0, &app_fit, th.text, true);
        text(p, 85, y + 38, 11.5, "অ্যান্ড্রয়েড আ্যাপ", th.med, false);
        text_right(p, SW - 34, y + 26, 12.0, "খুলুন", th.med, false);
        let id = format!("android:launch{}", i);
        p.register_button(16, y, CARD_W, 72, &id);
    }
    if apps.is_empty() {
        text_center(
            p,
            SW / 2,
            230,
            13.0,
            "কোনো অ্যান্ড্রয়েড আ্যাপ ইনস্টল নেই",
            th.dim,
            false,
        );
    }

    fab(p, "APK ইনস্টল", "android:apk");
}

// ─── Shared editor entry points (used by the input handler) ─────────────────
pub fn open_note(state: &mut SimState, id: usize) {
    if let Some(n) = state.notes.iter().find(|n| n.id == id) {
        state.notes_editing = true;
        state.notes_editing_title = false;
        state.notes_edit_id = Some(id);
        state.notes_edit_title = n.title.clone();
        state.notes_edit_content = n.content.clone();
        state.notes_edit_pinned = n.pinned;
        state.notes_cursor_pos = state.notes_edit_content.chars().count();
    }
}

fn visible_sms_threads(state: &SimState) -> Vec<(usize, &(String, String, String))> {
    let q = state.search_query.to_lowercase();
    state
        .sms_threads
        .iter()
        .enumerate()
        .filter(|(_, (name, preview, _))| {
            q.is_empty() || name.to_lowercase().contains(&q) || preview.to_lowercase().contains(&q)
        })
        .take(5)
        .collect()
}

fn visible_notes(state: &SimState) -> Vec<&Note> {
    let nq = state.search_query.to_lowercase();
    state
        .notes
        .iter()
        .filter(|n| match state.notes_filter {
            1 => n.category == "কাজ",
            2 => n.category == "ব্যক্তিগত",
            3 => n.category == "জরুরি",
            _ => true,
        })
        .filter(|n| {
            nq.is_empty()
                || n.title.to_lowercase().contains(&nq)
                || n.content.to_lowercase().contains(&nq)
        })
        .collect()
}

fn note_card_y(state: &SimState, target_id: usize) -> Option<i16> {
    let visible = visible_notes(state);
    let rows = visible.len() as i16;
    let max_scroll = (208 + rows * 100 - 700).max(0);
    let off = state.scroll_y.clamp(0, max_scroll);
    let mut y = 208 - off;
    for n in visible {
        if n.id == target_id {
            return Some(y.clamp(208, 630));
        }
        y += 100;
    }
    None
}

pub fn native_app_screen(id: &str) -> Option<Screen> {
    Some(match id {
        "phone" => Screen::AppPhone,
        "browser" => Screen::AppBrowser,
        "messages" => Screen::AppMessages,
        "files" => Screen::AppFiles,
        "settings" => Screen::AppSettings,
        "terminal" => Screen::AppTerminal,
        "softbus" => Screen::AppSoftBus,
        "memories" => Screen::AppMemories,
        "notes" => Screen::AppNotes,
        "calculator" => Screen::AppCalculator,
        "nilpkg" => Screen::AppNilPkg,
        "music" => Screen::AppMusic,
        "camera" => Screen::AppCamera,
        "services" => Screen::AppServices,
        "android" => Screen::AppAndroid,
        "update" => Screen::SettingsUpdate,
        _ => return None,
    })
}

pub fn settings_subpage(id: &str) -> Option<Screen> {
    Some(match id {
        "wifi" => Screen::SettingsWifi,
        "bluetooth" => Screen::SettingsBluetooth,
        "display" => Screen::SettingsDisplay,
        "sound" => Screen::SettingsSound,
        "security" => Screen::SettingsSecurity,
        "battery" => Screen::SettingsBattery,
        "storage" => Screen::SettingsStorage,
        "backup" => Screen::SettingsBackup,
        "language" => Screen::SettingsLanguage,
        "accessibility" => Screen::SettingsAccessibility,
        "vpn" => Screen::SettingsVpn,
        "update" => Screen::SettingsUpdate,
        "about" => Screen::SettingsAbout,
        _ => return None,
    })
}

// ─── Interaction ────────────────────────────────────────────────────────────

fn go_back(state: &mut SimState) {
    state.scroll_y = 0;
    state.show_touch_kbd = false;
    match state.screen {
        Screen::AppMessages => {
            if state.sms_composing {
                state.sms_composing = false;
                state.sms_selected_idx = None;
                return;
            }
            if state.search_focused || !state.search_query.is_empty() {
                state.search_query.clear();
                state.search_focused = false;
                return;
            }
        }
        Screen::AppNotes => {
            if state.notes_editing {
                state.notes_editing = false;
                state.notes_edit_id = None;
                return;
            }
            if state.search_focused || !state.search_query.is_empty() {
                state.search_query.clear();
                state.search_focused = false;
                return;
            }
        }
        Screen::AppBrowser => {
            if state.browser_is_editing_url {
                state.browser_is_editing_url = false;
                return;
            }
            if state.browser_page_open {
                state.browser_page_open = false;
                return;
            }
        }
        Screen::AppAndroid => {
            if state.android_running_app.is_some() {
                state.android_running_app = None;
                return;
            }
        }
        Screen::AppMemories => {
            if state.mem_view == 1 {
                state.mem_view = 0;
                state.mem_opening = false;
                return;
            }
            if state.mem_tab != 0 {
                state.mem_tab = 0;
                return;
            }
        }
        Screen::AppPhone if state.phone_saving_contact => {
            state.phone_saving_contact = false;
            return;
        }
        _ => {}
    }

    state.search_focused = false;
    state.screen = match state.screen {
        Screen::SettingsWifi
        | Screen::SettingsBluetooth
        | Screen::SettingsDisplay
        | Screen::SettingsSound
        | Screen::SettingsSecurity
        | Screen::SettingsBattery
        | Screen::SettingsStorage
        | Screen::SettingsLanguage
        | Screen::SettingsAccessibility
        | Screen::SettingsVpn
        | Screen::SettingsUpdate
        | Screen::SettingsAbout => Screen::AppSettings,
        Screen::SettingsBackup => Screen::SettingsStorage,
        Screen::PowerMenu => {
            state.recovery_mode = false;
            Screen::Home
        }
        Screen::InCall => Screen::AppPhone,
        Screen::NanoEditor => Screen::AppTerminal,
        Screen::AppCamera => Screen::Home,
        Screen::AppTerminal => Screen::Home,
        Screen::AppMemories => Screen::Home,
        _ => Screen::Home,
    };
}

fn push_recent(state: &mut SimState, id: &str, name: &str) {
    let canon = id.strip_prefix("app_").unwrap_or(id);
    state.recent_apps.retain(|(a, _, _, _)| {
        let a_canon = a.strip_prefix("app_").unwrap_or(a);
        a != id && a_canon != canon
    });
    state
        .recent_apps
        .insert(0, (id.to_string(), name.to_string(), String::new(), 0));
    state.recent_apps.truncate(8);
}

fn typable_digit(idx: usize) -> Option<char> {
    match idx {
        0..=8 => Some((b'1' + idx as u8) as char),
        10 => Some('0'),
        _ => None,
    }
}

fn enter_pin(state: &mut SimState, digit: char) {
    if state.pin_input.chars().count() >= 4 {
        return;
    }
    state.pin_input.push(digit);
    if state.pin_input.chars().count() == 4 {
        let entered = state.pin_input.clone();
        if state.verify_pin(&entered) {
            state.screen = Screen::Home;
            state.pin_input.clear();
            state.lock_error = false;
            state.refresh_storage();
        } else {
            state.lock_error = true;
            state.pin_input.clear();
        }
    }
}

fn toggle(state: &mut SimState, key: &str) -> bool {
    match key {
        "wifi" => state.wifi_enabled = !state.wifi_enabled,
        "bt" => {
            state.bt_enabled = !state.bt_enabled;
            if !state.bt_enabled {
                state.bt_scanning = false;
                state.bt_found.clear();
            }
        }
        "torch" => state.torch_enabled = !state.torch_enabled,
        "silent" => {
            if state.volume_level == 0 {
                state.volume_level = 60;
            } else {
                state.volume_level = 0;
            }
        }
        "rotation" => state.rotation_lock = !state.rotation_lock,
        "airplane" => {
            state.airplane = !state.airplane;
            if state.airplane {
                state.wifi_enabled = false;
                state.cellular_enabled = false;
                state.bt_enabled = false;
            } else {
                state.wifi_enabled = true;
                state.cellular_enabled = true;
            }
        }
        "cellular" => state.cellular_enabled = !state.cellular_enabled,
        "saver" => state.battery_saver = !state.battery_saver,
        "vibration" => state.vibration_enabled = !state.vibration_enabled,
        "encrypt" => state.encrypt_data = !state.encrypt_data,
        "locknotif" => state.lock_notifications = !state.lock_notifications,
        "autocorrect" => state.auto_correct = !state.auto_correct,
        "suggestions" => state.word_suggestions = !state.word_suggestions,
        "contrast" => state.high_contrast = !state.high_contrast,
        "reader" => state.screen_reader = !state.screen_reader,
        "vpn" => {
            state.vpn_enabled = !state.vpn_enabled;
            if state.vpn_enabled && state.vpn_profile.is_empty() {
                state.vpn_profile = "Onuron Tunnel".into();
            }
        }
        "autobackup" => state.auto_backup = !state.auto_backup,
        "clipboard" => state.clipboard_sync = !state.clipboard_sync,
        "android" => state.android_enabled = !state.android_enabled,
        _ => return false,
    }
    state.prefs_dirty = true;
    true
}

fn do_backup(state: &mut SimState) {
    let stamp = get_ist_date_str();
    let dir = state
        .storage_root
        .join("var")
        .join("backups")
        .join("latest");
    let _ = fs::remove_dir_all(&dir);
    let mut copied = 0usize;
    if fs::create_dir_all(&dir).is_ok() {
        for sub in ["etc", "music"] {
            let src = state.storage_root.join(sub);
            let dst = dir.join(sub);
            let _ = fs::create_dir_all(&dst);
            if let Ok(rd) = fs::read_dir(&src) {
                for e in rd.flatten() {
                    if e.path().is_file() && fs::copy(e.path(), dst.join(e.file_name())).is_ok() {
                        copied += 1;
                    }
                }
            }
        }
        let docs = state
            .storage_root
            .join("home")
            .join("joy")
            .join("Documents");
        let dst = dir.join("Documents");
        let _ = fs::create_dir_all(&dst);
        if let Ok(rd) = fs::read_dir(&docs) {
            for e in rd.flatten() {
                if e.path().is_file() && fs::copy(e.path(), dst.join(e.file_name())).is_ok() {
                    copied += 1;
                }
            }
        }
    }
    state.backup_last = stamp;
    state.backup_status = format!("{}টি ফাইল সংরক্ষিত হয়েছে", bn(copied));
    state.toast(&format!("ব্যাকআপ সম্পন্ন · {} ফাইল", bn(copied)));
}

fn check_update(state: &mut SimState) {
    let manifest = state.storage_root.join("etc").join("update-channel.json");
    state.update_checked = get_ist_date_str();
    match fs::read_to_string(&manifest) {
        Ok(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(v) => {
                let latest = v.get("version").and_then(|x| x.as_str()).unwrap_or("");
                if latest.is_empty() {
                    state.update_status = "চ্যানেল ম্যানিফেস্টে সংস্করণ নেই".into();
                } else if latest == "1.7.0" {
                    state.update_status = "আপনার সিস্টেম হালনাগাদ আছে".into();
                } else {
                    state.update_status = format!("নতুন সংস্করণ পাওয়া গেছে: {}", latest);
                }
            }
            Err(_) => state.update_status = "চ্যানেল ম্যানিফেস্ট পড়া যায়নি".into(),
        },
        Err(_) => {
            state.update_status = "চ্যানেল ম্যানিফেস্ট পাওয়া যায়নি (অফলাইন)".into();
        }
    }
}

/// Central action router for the redesigned shell. Returns true when the id was
/// consumed, so the legacy handler in main.rs keeps working for Terminal and
/// Memories.
pub fn handle_action(state: &mut SimState, id: &str) -> bool {
    if let Some(rest) = id.strip_prefix("app:") {
        if let Some(scr) = native_app_screen(rest) {
            let name = NATIVE_APPS
                .iter()
                .find(|a| a.id == rest)
                .map(|a| a.label.to_string())
                .unwrap_or_else(|| rest.to_string());
            push_recent(state, rest, &name);
            state.scroll_y = 0;
            state.search_query.clear();
            state.search_focused = false;
            state.show_touch_kbd = false;
            state.screen = scr;
            if rest == "settings" {
                state.screen = Screen::AppSettings;
            }
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("set:") {
        if let Some(scr) = settings_subpage(rest) {
            state.scroll_y = 0;
            state.screen = scr;
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("tg:") {
        return toggle(state, rest);
    }
    if id == "back" || id == "gesture:back" {
        go_back(state);
        return true;
    }
    if id == "gesture:home" {
        state.screen = Screen::Home;
        state.scroll_y = 0;
        state.search_focused = false;
        state.show_touch_kbd = false;
        return true;
    }
    if id == "gesture:recents" {
        state.show_touch_kbd = false;
        state.screen = Screen::Recents;
        return true;
    }
    if id == "lock:notif_hint" {
        state.toast("দেখতে আগে আনলক করুন");
        return true;
    }
    if id == "lock:pin_hint" {
        state.toast("আনলক করতে ৪ অঙ্কের পিন দিন");
        return true;
    }
    if id == "lock:emergency" {
        let erss = sim_emergency::classify_emergency_number("112");
        state.dial_number = if erss.normalized_number.is_empty() {
            "112".to_string()
        } else {
            erss.normalized_number
        };
        state.phone_tab = 0;
        state.phone_saving_contact = false;
        state.show_touch_kbd = false;
        state.screen = Screen::AppPhone;
        state.toast("জরুরি ১১২ বাইপাস মোড (লকস্ক্রিন) [SIMULATED]");
        return true;
    }
    if id == "search:focus" {
        state.search_focused = true;
        return true;
    }
    if id == "search:clear" {
        state.search_query.clear();
        state.search_focused = false;
        return true;
    }
    if id == "android_shelf" {
        state.scroll_y = 0;
        state.screen = Screen::AppAndroid;
        return true;
    }
    if id == "open_drawer" {
        state.scroll_y = 0;
        state.screen = Screen::AppDrawer;
        return true;
    }
    if id == "open_control" {
        state.screen = if state.screen == Screen::ControlCenter {
            Screen::Home
        } else {
            Screen::ControlCenter
        };
        return true;
    }
    if id == "close_control" {
        state.screen = Screen::Home;
        return true;
    }
    if id == "notif_clear" {
        let visible = state.notifications.len().min(3);
        for i in 0..visible {
            state.emit_dissolve(ui::MARGIN, 466 + (i as i16) * 74, ui::CARD_W, 64);
        }
        state.notifications.clear();
        state.screen = Screen::Home;
        return true;
    }
    if let Some(rest) = id.strip_prefix("notif:dismiss:") {
        let idx: usize = rest.parse().unwrap_or(0);
        if idx < state.notifications.len() {
            state.notifications.remove(idx);
            let y = 466 + (idx.min(2) as i16) * 74;
            state.emit_dissolve(ui::MARGIN, y, ui::CARD_W, 64);
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("notif:open:") {
        let idx: usize = rest.parse().unwrap_or(0);
        if idx < state.notifications.len() {
            let n = state.notifications.remove(idx);
            state.scroll_y = 0;
            state.screen = match n.app.as_str() {
                "বার্তা" => Screen::AppMessages,
                "ফোন" => Screen::AppPhone,
                "সেটিংস" => Screen::AppSettings,
                "সিস্টেম" | "আপডেট" => Screen::SettingsUpdate,
                _ => Screen::Home,
            };
        } else {
            state.screen = Screen::Home;
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("notif:") {
        let idx: usize = rest.parse().unwrap_or(0);
        if idx < state.notifications.len() {
            state.notifications.remove(idx);
        }
        state.screen = Screen::Home;
        return true;
    }
    if id == "recents_clear" {
        let rail_x = state.recents_rail_x - state.recents_drag_dx;
        for i in 0..state.recent_apps.len() {
            let x = (60.0 - rail_x + i as f32 * 286.0).round() as i16;
            if x + 268 > 0 && x < ui::SW {
                state.emit_dissolve(x, 90, 268, 470);
            }
        }
        state.recent_apps.clear();
        state.recents_scroll_offset = 0;
        state.recents_rail_x = 0.0;
        state.recents_drag_dx = 0.0;
        state.recents_drag_dy = 0.0;
        state.recents_drag_idx = None;
        state.screen = Screen::Home;
        return true;
    }
    if let Some(rest) = id.strip_prefix("rec_close:") {
        if let Some(idx) = state
            .recent_apps
            .iter()
            .position(|(app_id, _, _, _)| app_id == rest)
        {
            let rail_x = state.recents_rail_x - state.recents_drag_dx;
            let x = (60.0 - rail_x + idx as f32 * 286.0).round() as i16;
            let y = if state.recents_drag_idx == Some(idx) && state.recents_drag_dy < 0.0 {
                (90.0 + state.recents_drag_dy).round() as i16
            } else {
                90
            };
            state.emit_dissolve(x, y, 268, 470);
        }
        state.recent_apps.retain(|(app_id, _, _, _)| app_id != rest);
        let max_sc = state.recent_apps.len().saturating_sub(1);
        state.recents_scroll_offset = state.recents_scroll_offset.min(max_sc);
        state.recents_drag_idx = None;
        state.recents_drag_dy = 0.0;
        return true;
    }
    if let Some(rest) = id.strip_prefix("rec:") {
        let clean = rest.strip_prefix("app_").unwrap_or(rest);
        let mapped = if clean == "calc" { "calculator" } else { clean };
        if let Some(scr) = native_app_screen(mapped) {
            state.screen = scr;
        } else {
            state.screen = Screen::Home;
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("power_") {
        match rest {
            "off" => {
                state.save_prefs();
                state.exit_requested = true;
            }
            "restart" => {
                let mut fresh = SimState::new();
                fresh.load_prefs();
                fresh.set_theme_from_mode();
                fresh.refresh_storage();
                fresh.pin = state.pin.clone();
                fresh.user_name = state.user_name.clone();
                fresh.screen = Screen::Lockscreen;
                *state = fresh;
            }
            "recovery" => {
                state.recovery_mode = true;
                state.toast("রিকভারি মোড: nilinit একক-ব্যবহারকারী শেল");
            }
            _ => {
                state.recovery_mode = false;
                state.screen = Screen::Home;
            }
        }
        return true;
    }
    if id == "oobe_next" {
        if let Screen::Oobe(s) = state.screen {
            state.screen = Screen::Oobe((s + 1).min(2));
        }
        return true;
    }
    if id == "oobe_done" {
        if state.oobe_pin.chars().count() == 4 {
            let pin = state.oobe_pin.clone();
            if !state.set_pin(&pin) {
                state.toast("পিন সংরক্ষণ ব্যর্থ");
                return true;
            }
            state.oobe_pin.clear();
            state.prefs_dirty = true;
            state.save_prefs();
            if state.pin_change {
                state.pin_change = false;
                state.screen = Screen::AppSettings;
                state.toast("পিন পরিবর্তন হয়েছে");
            } else {
                state.screen = Screen::Lockscreen;
            }
        } else {
            state.toast("চার অঙ্কের পিন দিন");
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("oobe_lang:") {
        state.oobe_lang = rest.parse().unwrap_or(0);
        state.lang = state.oobe_lang as u8;
        return true;
    }
    if let Some(rest) = id.strip_prefix("oobepin_") {
        if let Some(d) = typable_digit(rest.parse().unwrap_or(99)) {
            if state.oobe_pin.chars().count() < 4 {
                state.oobe_pin.push(d);
            }
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("pin_") {
        if let Some(d) = typable_digit(rest.parse().unwrap_or(99)) {
            enter_pin(state, d);
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("dial_") {
        if let Some(d) = typable_digit(rest.parse().unwrap_or(99)) {
            state.dial_number.push(d);
        } else {
            match rest.parse::<usize>().unwrap_or(99) {
                9 => state.dial_number.push('*'),
                11 => state.dial_number.push('#'),
                _ => {}
            }
        }
        return true;
    }
    if id == "phone:call" || id.starts_with("phone:call") {
        if !state.dial_number.is_empty() {
            state.call_active = true;
            state.call_duration_ticks = 0;
            state.screen = Screen::InCall;
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("phone:tab") {
        state.phone_tab = rest.parse().unwrap_or(0);
        return true;
    }
    if id == "sms:new" {
        state.sms_composing = true;
        state.sms_focus_to = true;
        state.sms_input_to.clear();
        state.sms_input_body.clear();
        return true;
    }
    if id == "sms:focus_to" {
        state.sms_focus_to = true;
        return true;
    }
    if id == "sms:focus_body" {
        state.sms_focus_to = false;
        return true;
    }
    if let Some(rest) = id.strip_prefix("sms:quick:") {
        state.sms_input_to = rest.to_string();
        state.sms_focus_to = false;
        return true;
    }
    if id == "ime:cycle" || id == "kbd:ime" {
        state.apply_ime_commit();
        state.sim_ime_lang = (state.sim_ime_lang + 1) % 3;
        state.toast(&format!("কীবোর্ড: {}", state.ime_lang_label()));
        return true;
    }
    if id == "kbd:toggle" {
        state.show_touch_kbd = !state.show_touch_kbd;
        return true;
    }
    if id == "kbd:hide" {
        state.show_touch_kbd = false;
        return true;
    }
    if id == "kbd:sym" {
        state.kbd_symbols = !state.kbd_symbols;
        return true;
    }
    if id == "kbd:bnpage" {
        state.kbd_bn_page = (state.kbd_bn_page + 1) % 3;
        state.kbd_symbols = false;
        return true;
    }
    if id == "kbd:commit" {
        state.apply_ime_commit();
        return true;
    }
    if id == "kbd:bksp" {
        state.backspace_active_input();
        return true;
    }
    if id == "kbd:enter" {
        state.enter_active_input();
        return true;
    }
    if id == "kbd:space" {
        if state.sim_ime_lang > 0 {
            state.apply_ime_commit();
        }
        state.insert_active_char(' ');
        return true;
    }
    if let Some(rest) = id.strip_prefix("kbd:ch:") {
        for ch in rest.chars() {
            state.insert_active_char(ch);
        }
        return true;
    }
    if id == "sms:send" {
        if !state.sms_input_to.trim().is_empty() && !state.sms_input_body.trim().is_empty() {
            state.apply_ime_commit();
            state.sms_threads.insert(
                0,
                (
                    state.sms_input_to.clone(),
                    state.sms_input_body.clone(),
                    "এখন".into(),
                ),
            );
            state.save_sms_to_disk();
            state.sms_composing = false;
            state.sms_input_to.clear();
            state.sms_input_body.clear();
            state.show_touch_kbd = false;
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("sms:del:") {
        if let Ok(idx) = rest.parse::<usize>() {
            if idx < state.sms_threads.len() {
                let y = visible_sms_threads(state)
                    .iter()
                    .position(|(orig_idx, _)| *orig_idx == idx)
                    .map(|row_idx| 160 + (row_idx as i16) * 72)
                    .unwrap_or_else(|| 160 + (idx.min(4) as i16) * 72);
                state.sms_threads.remove(idx);
                state.save_sms_to_disk();
                state.emit_dissolve(ui::MARGIN, y, ui::CARD_W, 72);
            }
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("sms:thread") {
        let idx: usize = rest.parse().unwrap_or(0);
        if let Some((name, _, _)) = state.sms_threads.get(idx) {
            state.sms_input_to = name.clone();
            state.sms_input_body.clear();
            state.sms_focus_to = false;
            state.sms_composing = true;
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("files:cd") {
        state.current_path = rest.to_string();
        return true;
    }
    if let Some(rest) = id.strip_prefix("files:open") {
        let idx: usize = rest.parse().unwrap_or(0);
        if let Some((name, _, is_dir)) = state.fs_list().get(idx).cloned() {
            if is_dir {
                let next = if state.current_path.ends_with('/') {
                    format!("{}{}", state.current_path, name)
                } else {
                    format!("{}/{}", state.current_path, name)
                };
                state.current_path = next;
            } else {
                state.toast(&format!("{} · পড়া হয়েছে", name));
            }
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("notes:filter") {
        state.notes_filter = rest.parse().unwrap_or(0);
        return true;
    }
    if id == "note:new" {
        let id = state.notes.iter().map(|n| n.id).max().unwrap_or(0) + 1;
        state.notes.insert(
            0,
            Note {
                id,
                title: String::new(),
                content: String::new(),
                category: "সাধারণ".into(),
                updated: get_ist_date_str(),
                pinned: false,
                color: 0xD9A441,
            },
        );
        open_note(state, id);
        return true;
    }
    if let Some(rest) = id.strip_prefix("note:del:") {
        if let Ok(target_id) = rest.parse::<usize>() {
            if state.notes.iter().any(|n| n.id == target_id) {
                let y = note_card_y(state, target_id).unwrap_or(208);
                state.notes.retain(|n| n.id != target_id);
                if state.notes_edit_id == Some(target_id) {
                    state.notes_edit_id = None;
                    state.notes_editing = false;
                }
                state.save_notes_to_disk();
                state.emit_dissolve(ui::MARGIN, y, ui::CARD_W, 90);
            }
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("note:open") {
        open_note(state, rest.parse().unwrap_or(0));
        return true;
    }
    if id == "note:focus_title" {
        state.notes_editing_title = true;
        return true;
    }
    if id == "note:focus_body" {
        state.notes_editing_title = false;
        return true;
    }
    if id == "note:cancel" {
        state.notes_editing = false;
        state.show_touch_kbd = false;
        return true;
    }
    if id == "note:save" {
        state.apply_ime_commit();
        let title = if state.notes_edit_title.trim().is_empty() {
            "শিরোনামহীন নোট".to_string()
        } else {
            state.notes_edit_title.clone()
        };
        let body = state.notes_edit_content.clone();
        let today = get_ist_date_str();
        if let Some(id) = state.notes_edit_id {
            if let Some(n) = state.notes.iter_mut().find(|n| n.id == id) {
                n.title = title;
                n.content = body;
                n.updated = today;
            }
        }
        state.save_notes_to_disk();
        state.notes_editing = false;
        state.show_touch_kbd = false;
        state.toast("নোট সংরক্ষিত");
        return true;
    }
    if let Some(rest) = id.strip_prefix("calc:key") {
        state.exec_calc_press(rest);
        return true;
    }
    if let Some(rest) = id.strip_prefix("calc:fn") {
        let idx: usize = rest.parse().unwrap_or(0);
        let token = ["sin(", "cos(", "√(", "π"][idx.min(3)];
        if state.calc_expr == "০" || state.calc_expr == "0" {
            state.calc_expr = token.to_string();
        } else {
            state.calc_expr.push_str(token);
        }
        state.calc_result.clear();
        return true;
    }
    if id == "music:toggle" {
        state.music_playing = !state.music_playing;
        return true;
    }
    if id == "music:prev" {
        state.music_track_idx = state.music_track_idx.saturating_sub(1);
        state.media_progress_ticks = 0;
        return true;
    }
    if id == "music:next" {
        let n = state.tracks().len().max(1);
        state.music_track_idx = (state.music_track_idx + 1) % n;
        state.media_progress_ticks = 0;
        return true;
    }
    if let Some(rest) = id.strip_prefix("music:track") {
        state.music_track_idx = rest.parse().unwrap_or(0);
        state.media_progress_ticks = 0;
        state.music_playing = true;
        return true;
    }
    if id == "browser:omni" {
        state.browser_is_editing_url = true;
        state.browser_url_input = state.browser_url.clone();
        state.browser_cursor_pos = state.browser_url_input.chars().count();
        return true;
    }
    if id == "browser:close" || id == "browser:start" {
        state.browser_page_open = false;
        state.browser_is_editing_url = false;
        state.show_touch_kbd = false;
        return true;
    }
    if id == "browser:reload" {
        if !state.browser_url.is_empty() {
            state.browser_pending_nav = Some(state.browser_url.clone());
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("browser:hist") {
        let idx: usize = rest.parse().unwrap_or(0);
        let entry = state
            .browser_history
            .iter()
            .rev()
            .nth(idx)
            .map(|h| (h.url.clone(), h.title.clone()));
        if let Some((url, title)) = entry {
            browser_open(state, &url, &title);
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("browser:short") {
        let idx: usize = rest.parse().unwrap_or(0);
        let targets = [
            ("https://bn.m.wikipedia.org", "উইকিপিডিয়া"),
            ("https://www.google.com", "Google"),
            ("https://news.google.com", "সংবাদ"),
            ("https://www.openstreetmap.org", "মানচিত্র"),
        ];
        let (url, title) = targets[idx.min(3)];
        browser_open(state, url, title);
        return true;
    }
    if id == "browser:newtab" {
        state.browser_next_tab_id += 1;
        state.browser_tabs.push(BrowserTab {
            id: state.browser_next_tab_id,
            title: "নতুন ট্যাব".into(),
            url: "about:blank".into(),
        });
        state.browser_active_tab = state.browser_tabs.len() - 1;
        state.toast("নতুন ট্যাব");
        return true;
    }
    if id == "browser:save" {
        // A bookmark button is a toggle: pressing it on a bookmarked page
        // removes the bookmark, and it never stores an empty URL.
        if state.browser_url.trim().is_empty() {
            state.toast("আগে একটি পৃষ্ঠা খুলুন");
            return true;
        }
        let bookmarked = state.browser_toggle_bookmark();
        state.toast(if bookmarked {
            "বুকমার্ক সংরক্ষিত"
        } else {
            "বুকমার্ক মুছে ফেলা হয়েছে"
        });
        return true;
    }

    if let Some(rest) = id.strip_prefix("camera:mode") {
        state.camera_mode = rest.parse().unwrap_or(0);
        return true;
    }
    if id == "camera:shutter" {
        let dir = state.storage_root.join("dcim");
        let _ = fs::create_dir_all(&dir);
        let name = format!("IMG-{}.txt", state.media_progress_ticks);
        let note = "OnuronOS camera capture placeholder: V4L2 sensor not attached in simulator.\n";
        if fs::write(dir.join(name), note).is_ok() {
            state.toast("ছবি সংরক্ষিত (সিমুলেটেড সেন্সর)");
        }
        return true;
    }
    if id == "camera:switch" {
        state.camera_zoom = if state.camera_zoom == "১X" {
            "২X".into()
        } else {
            "১X".into()
        };
        return true;
    }
    if id == "camera:gallery" {
        state.toast("/data/dcim খোলা হচ্ছে");
        return true;
    }
    if id == "softbus:send" {
        state.toast("ফাইল পাঠানো হয়েছে (সফটবাস)");
        return true;
    }
    if id == "softbus:handoff_music" || id.starts_with("softbus:quick") {
        let idx = id
            .strip_prefix("softbus:quick")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let target = state
            .softbus_peers
            .get(idx)
            .map(|(n, _)| n.clone())
            .unwrap_or_else(|| "ডিভাইস".into());
        let env = nilbus_client::SoftBusHandoffEnvelope {
            target_device_id: target.clone(),
            app_id: "music".into(),
            capability: nilbus_client::SoftBusCapability::TaskHandoff,
            state_json: format!(
                r#"{{"playing":{},"track":{}}}"#,
                state.music_playing, state.music_track_idx
            ),
        };
        match nilbus_client::SoftBusClient::send_handoff_envelope(&env) {
            Ok(ack) => {
                state.softbus_handoff_status = format!("হ্যান্ডঅফ সম্পন্ন: {}", ack.detail);
                state.toast(&format!("{} তে হ্যান্ডঅফ সম্পন্ন", target));
            }
            Err(_) => {
                state.softbus_handoff_status =
                    format!("ডেমন অফলাইন · [SIMULATED] হ্যান্ডঅফ → {}", target);
                state.toast(&format!("{} (সিমুলেটেড হ্যান্ডঅফ)", target));
            }
        }
        return true;
    }
    if id.starts_with("softbus:peer") {
        let idx = id
            .strip_prefix("softbus:peer")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        if let Some((name, status)) = state.softbus_peers.get_mut(idx) {
            *status = if status == "সংযুক্ত" {
                "প্রস্তুত".into()
            } else {
                "সংযুক্ত".into()
            };
            let msg = format!("{} · {}", name, status);
            state.toast(&msg);
        }
        return true;
    }
    if id == "svc:toggle_psp" {
        state.service_psp_registered = !state.service_psp_registered;
        state.toast(if state.service_psp_registered {
            "UPI PSP হ্যান্ডলার যুক্ত"
        } else {
            "UPI PSP হ্যান্ডলার সরানো হয়েছে"
        });
        return true;
    }
    if id == "svc:upi_dispatch" {
        let mut router = nilrt::IntentRouter::with_native_defaults();
        if state.service_psp_registered {
            router.register(nilrt::IntentHandler {
                scheme: nilrt::IntentScheme::UpiPay,
                label: "BHIM / UPI কনটেইনার".into(),
                kind: nilrt::HandlerKind::AndroidContainer {
                    pkg_id: "in.org.npci.upiapp".into(),
                },
                requires_network: true,
            });
        }
        match router.dispatch(&state.service_upi_uri) {
            Ok(nilrt::IntentDispatchResult::Routed { intent, handler }) => {
                let pa = intent.upi.as_ref().map(|u| u.pa.as_str()).unwrap_or("");
                let am = intent
                    .upi
                    .as_ref()
                    .and_then(|u| u.am.as_deref())
                    .unwrap_or("0");
                state.service_intent_status =
                    format!("রাউটেড → {} ({} · ₹{})", handler.label, pa, am);
                state.toast("UPI ইন্টেন্ট সফলভাবে রাউট হয়েছে");
            }
            Ok(nilrt::IntentDispatchResult::NoHandler { intent, .. }) => {
                let pa = intent.upi.as_ref().map(|u| u.pa.as_str()).unwrap_or("");
                state.service_intent_status = format!("যাচাইকৃত ({}) · কোনো PSP অ্যাপ ইনস্টল নেই", pa);
                state.toast("কোনো UPI PSP অ্যাপ যুক্ত নেই");
            }
            Err(e) => {
                state.service_intent_status = format!("ত্রুটি: {}", e);
                state.toast("অবৈধ UPI URI");
            }
        }
        return true;
    }
    if id == "svc:geo_test" {
        match nilrt::parse_intent_uri("geo:22.5726,88.3639?q=Kolkata") {
            Ok(parsed) => {
                state.service_intent_status = format!("Geo অবস্থান: {}", parsed.target);
                state.toast("Geo স্থানাঙ্ক যাচাই সম্পন্ন");
            }
            Err(e) => state.service_intent_status = format!("ত্রুটি: {}", e),
        }
        return true;
    }
    if id == "svc:emergency_112" || id == "svc:emergency_911" {
        let num = if id == "svc:emergency_112" {
            "112"
        } else {
            "911"
        };
        let cls = sim_emergency::classify_emergency_number(num);
        state.dial_number = if cls.normalized_number.is_empty() {
            num.to_string()
        } else {
            cls.normalized_number
        };
        state.phone_tab = 0;
        state.phone_saving_contact = false;
        state.show_touch_kbd = false;
        state.screen = Screen::AppPhone;
        state.toast(&format!("জরুরি নম্বর {} প্রস্তুত [SIMULATED]", num));
        return true;
    }
    if id == "svc:cap_probe" {
        const SAMPLE_CAP_XML: &str = r#"<alert xmlns="urn:oasis:names:tc:emergency:cap:1.2">
  <identifier>NDMA-SACHET-WB-2026-4370</identifier>
  <sender>ndma@sachet.gov.in</sender>
  <sent>2026-12-04T12:00:00+05:30</sent>
  <status>Actual</status>
  <msgType>Alert</msgType>
  <scope>Public</scope>
  <info>
    <language>en-IN</language>
    <category>Met</category>
    <event>Cyclone Advisory</event>
    <urgency>Immediate</urgency>
    <severity>Extreme</severity>
    <certainty>Observed</certainty>
    <parameter><valueName>CBS_CHANNEL</valueName><value>4370</value></parameter>
    <area><areaDesc>Kolkata WB</areaDesc></area>
  </info>
</alert>"#;
        match sim_cbs::parse_cap_alert(SAMPLE_CAP_XML) {
            Ok(alert) => {
                let channel = alert.resolved_cbs_channel();
                let prio = sim_cbs::compute_alert_priority(&alert, channel);
                let event = alert
                    .primary_info()
                    .map(|i| i.event.as_str())
                    .unwrap_or("Sachet Alert");
                let area = alert
                    .area_descriptions()
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "India".into());
                state.alert_cap_summary = format!(
                    "CAP ১.২ (Ch {}): {} · {} [{:?}] [SIMULATED]",
                    bn(channel),
                    event,
                    area,
                    prio
                );
                state.toast("Sachet CAP ১.২ সতর্কতা যাচাই সম্পন্ন [SIMULATED]");
            }
            Err(e) => {
                state.alert_cap_summary = format!("Sachet CAP ত্রুটি: {} [SIMULATED]", e);
                state.toast("Sachet CAP পার্সিং ব্যর্থ [SIMULATED]");
            }
        }
        return true;
    }
    if id == "svc:navic_probe" {
        let gga = "$GNGGA,123519,2234.3560,N,08821.8340,E,1,14,0.8,12.4,M,0.0,M,,*44";
        let gigsv = "$GIGSV,1,1,04,01,55,140,42,02,48,210,39*75";
        let fix = nilhal::gnss::parse_nmea_stream(&[gga, gigsv]);
        state.navic_fix_summary = if fix.navic_active {
            format!(
                "NavIC সক্রিয় · {} উপগ্রহ · {:.2}°N [SIMULATED]",
                bn(fix.satellites_used),
                fix.latitude
            )
        } else {
            "NavIC/GNSS হার্ডওয়্যার অনুপস্থিত [SIMULATED]".into()
        };
        state.toast("NMEA / NavIC ডিকোড সম্পন্ন");
        return true;
    }
    if id == "svc:passkey_enroll" {
        state.passkey_enrolled = !state.passkey_enrolled;
        if state.passkey_enrolled {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(b"onuronos-fido2-ed25519:upi.npci.org.in:challenge-2026");
            let digest = h.finalize();
            let hex: String = digest
                .iter()
                .take(8)
                .map(|b| format!("{:02x}", b))
                .collect();
            state.passkey_sig_preview = format!("SHA-256 চ্যালেঞ্জ যাচাই: {} [SIMULATED]", hex);
            state.toast("Ed25519 Passkey সক্রিয় (upi.npci.org.in) [SIMULATED]");
        } else {
            state.passkey_sig_preview.clear();
            state.toast("Passkey নিষ্ক্রিয়");
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("nilpkg:filter") {
        state.nilpkg_filter = rest.parse().unwrap_or(0);
        return true;
    }
    if id == "nilpkg:key" {
        let key_dir = state.storage_root.join("etc").join("keys");
        state.publisher_verified = fs::read_dir(&key_dir)
            .map(|r| r.count() > 0)
            .unwrap_or(false);
        state.toast(if state.publisher_verified {
            "প্রকাশকের কী যাচাই করা হয়েছে"
        } else {
            "কোনো প্রকাশক কী পাওয়া যায়নি"
        });
        return true;
    }
    if id.starts_with("nilpkg:pkg") {
        state.toast("প্যাকেজ খোলা হচ্ছে");
        return true;
    }
    if let Some(rest) = id.strip_prefix("android:launch") {
        let idx: usize = rest.parse().unwrap_or(0);
        let apps = state.android_installed_apps();
        if let Some((name, _pkg)) = apps.get(idx) {
            let url = state
                .android_store_apps
                .iter()
                .find(|a| &a.name == name)
                .map(|a| a.apk_url.clone())
                .unwrap_or_else(|| "https://example.org".into());
            state.browser_url = url;
            state.browser_title = name.clone();
            push_recent(state, "android", name);
            state.screen = Screen::AppBrowser;
        }
        return true;
    }
    if id == "android:close" {
        state.android_running_app = None;
        return true;
    }
    if id == "android:apk" {
        state.toast("APK ইনস্টল: nilandroidd স্যান্ডবক্স প্রস্তুত");
        return true;
    }
    if let Some(rest) = id.strip_prefix("android:") {
        // Home-screen Android shortcuts must enter the compatibility store's
        // isolated runtime.  They used to fall through to the browser, which
        // made every Android app look like a web bookmark.
        let pkg = match rest {
            "youtube" => "com.google.android.youtube",
            "telegram" => "org.telegram.messenger",
            "wikipedia" => "org.wikipedia",
            "maps" => "com.google.android.apps.maps",
            "instagram" => "com.Instagram.android",
            "callofduty" => "com.activision.callofduty.shooter",
            "spotify" => "com.spotify.music",
            "g2048" => "com.gabriele.2048",
            _ => "",
        };
        if let Some(idx) = state
            .android_store_apps
            .iter()
            .position(|a| a.pkg_id == pkg)
        {
            state.android_running_app = Some(idx);
            state.android_search_focused = false;
            push_recent(state, "app_android", rest);
            state.screen = Screen::AppAndroid;
        }
        return true;
    }
    if id == "status_wifi" {
        state.screen = Screen::SettingsWifi;
        return true;
    }
    if id == "status_bt" {
        state.screen = Screen::SettingsBluetooth;
        return true;
    }
    if id == "status_battery" {
        state.screen = Screen::SettingsBattery;
        return true;
    }
    if id == "status_location" {
        state.location_enabled = !state.location_enabled;
        state.prefs_dirty = true;
        return true;
    }
    if let Some(rest) = id.strip_prefix("wifi:") {
        let idx: usize = rest.parse().unwrap_or(0);
        let name = ["হোম নেটওয়ার্ক", "প্রতিবেশী-নেট", "ক্যাফে-ফ্রি"][idx.min(2)];
        state.toast(&format!("{} তে সংযুক্ত", name));
        state.wifi_enabled = true;
        state.prefs_dirty = true;
        return true;
    }
    if id == "bt_scan" {
        state.bt_scanning = true;
        state.bt_found = vec!["ডিভাইস গ".into()];
        state.toast("স্ক্যান শুরু হয়েছে");
        return true;
    }
    if id == "bt_pair" {
        state.bt_scanning = false;
        state.toast("ডিভাইস জোড়া হয়েছে");
        return true;
    }
    if id.starts_with("btdev:") {
        state.toast("ডিভাইস নির্বাচিত");
        return true;
    }
    if id == "backup_now" {
        do_backup(state);
        return true;
    }
    if id == "update:check" {
        check_update(state);
        return true;
    }
    if id == "vpn:add" {
        state.vpn_profile = "Onuron Tunnel".into();
        state.toast("প্রোফাইল যোগ হয়েছে");
        state.prefs_dirty = true;
        return true;
    }
    if id.starts_with("vpn:") {
        state.toast("প্রোফাইল নির্বাচন");
        return true;
    }
    if id == "sec:pin" {
        state.oobe_pin.clear();
        state.pin_change = true;
        state.screen = Screen::Oobe(2);
        return true;
    }
    if id == "sec:perm" {
        state.perm_dialog = true;
        return true;
    }
    if id == "sec:perm-close" {
        state.perm_dialog = false;
        return true;
    }
    if id == "opt:refresh" {
        state.refresh_hz = if state.refresh_hz >= 120 { 60 } else { 120 };
        state.prefs_dirty = true;
        return true;
    }
    if id == "opt:timeout" {
        state.screen_timeout = match state.screen_timeout {
            15 => 30,
            30 => 60,
            60 => 120,
            _ => 15,
        };
        state.prefs_dirty = true;
        return true;
    }
    if id == "opt:ringtone" {
        state.ringtone = match state.ringtone.as_str() {
            "ডিফল্ট" => "নীল সুর".into(),
            "নীল সুর" => "ভোর".into(),
            _ => "ডিফল্ট".into(),
        };
        state.prefs_dirty = true;
        return true;
    }
    if id == "opt:lang" {
        state.locale_code = match state.locale_code.as_str() {
            "bn-IN" => {
                state.lang = 1;
                "hi-IN".into()
            }
            "hi-IN" => {
                state.lang = 1;
                "en-IN".into()
            }
            "en-IN" => {
                state.lang = 1;
                "en-US".into()
            }
            _ => {
                state.lang = 0;
                "bn-IN".into()
            }
        };
        state.prefs_dirty = true;
        return true;
    }
    if id == "opt:layout" {
        state.keyboard_layout = match state.keyboard_layout.as_str() {
            "বাংলা (ফোনেটিক)" => "বাংলা (ইনস্ক্রিপ্ট)".into(),
            "বাংলা (ইনস্ক্রিপ্ট)" => "হিন্দি (দেবনাগরী)".into(),
            "হিন্দি (দেবনাগরী)" => "English (QWERTY)".into(),
            _ => "বাংলা (ফোনেটিক)".into(),
        };
        state.prefs_dirty = true;
        return true;
    }
    if id == "opt:layout2" {
        state.secondary_keyboard = if state.secondary_keyboard == "English" {
            "বাংলা".into()
        } else {
            "English".into()
        };
        state.prefs_dirty = true;
        return true;
    }
    if let Some(rest) = id.strip_prefix("theme_") {
        // 0 light, 1 dark, 2 amoled, 3 auto — one table in ui::ThemeMode.
        state.theme_mode = ui::ThemeMode::from_u8(rest.parse::<u8>().unwrap_or(1)).as_u8();
        state.set_theme_from_mode();
        state.prefs_dirty = true;
        return true;
    }
    if id == "noop" {
        return true;
    }
    if let Some(rest) = id.strip_prefix("sl:") {
        let _ = rest;
        return true;
    }
    false
}

/// Continuous drag handling for the slider cards. Returns true when a control
/// consumed the pointer, so callers can skip tap routing.
pub fn drag_slider(state: &mut SimState, x: i16, y: i16) -> bool {
    let bx = 34;
    let bw = (SW - 68).max(1) as f32;
    let ratio = (((x - bx) as f32 / bw).clamp(0.0, 1.0) * 100.0) as u8;
    // Bands cover the whole card, so a press anywhere on a slider row grabs it
    // (previously only the 34px strip around the track responded).
    match state.screen {
        Screen::ControlCenter => {
            // Brightness split card moved to y 290..358 in the 3.0 pill
            // layout; the track itself is x 28..178 inside the card.
            if (290..358).contains(&y) && (16..=190).contains(&x) {
                let c_ratio = (((x - 28) as f32 / 150.0).clamp(0.0, 1.0) * 100.0) as u8;
                state.brightness_level = c_ratio.clamp(15, 100);
                state.prefs_dirty = true;
                return true;
            }
        }
        Screen::SettingsDisplay => {
            if (268..338).contains(&y) {
                state.brightness_level = ratio.clamp(15, 100);
                state.prefs_dirty = true;
                return true;
            }
            if (354..424).contains(&y) {
                state.font_size_pct = ratio.clamp(25, 150);
                state.prefs_dirty = true;
                return true;
            }
        }
        Screen::SettingsSound => {
            if (104..174).contains(&y) {
                state.ring_vol = ratio;
                state.prefs_dirty = true;
                return true;
            }
            if (190..260).contains(&y) {
                state.volume_level = ratio;
                state.prefs_dirty = true;
                return true;
            }
            if (276..346).contains(&y) {
                state.alarm_vol = ratio;
                state.prefs_dirty = true;
                return true;
            }
        }
        Screen::SettingsAccessibility if (104..174).contains(&y) => {
            state.font_size_pct = ratio.clamp(25, 150);
            state.prefs_dirty = true;
            return true;
        }
        _ => {}
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_and_note_focus_quick_pick_and_ime_actions_work() {
        let fonts = FontEngine::load();
        let mut st = SimState::new();
        st.screen = Screen::AppMessages;
        assert!(handle_action(&mut st, "sms:new"));
        assert!(st.sms_composing);
        assert!(st.sms_focus_to);

        // Paint compose view and verify all expected controls are registered.
        let mut buf = vec![0u32; SCREEN_WIDTH * SCREEN_HEIGHT];
        let ids: Vec<String> = {
            let mut p =
                FramePainter::new(&mut buf, SCREEN_WIDTH, SCREEN_HEIGHT, &fonts, Palette::Dark);
            render_app_messages(&mut p, &st);
            p.buttons.iter().map(|b| b.id.clone()).collect()
        };
        for expected in [
            "back",
            "ime:cycle",
            "sms:focus_to",
            "sms:focus_body",
            "sms:quick:মা",
            "sms:quick:অর্জুন",
            "sms:quick:নীলহেল্প",
            "sms:quick:১১২",
            "sms:send",
        ] {
            assert!(ids.iter().any(|id| id == expected), "missing {expected}");
        }
        for id in &ids {
            assert!(handle_action(&mut st, id), "unhandled compose id {id}");
        }

        // Quick pick sets recipient and advances focus to body.
        assert!(handle_action(&mut st, "sms:quick:মা"));
        assert_eq!(st.sms_input_to, "মা");
        assert!(!st.sms_focus_to);
        assert!(handle_action(&mut st, "sms:focus_to"));
        assert!(st.sms_focus_to);
        assert!(handle_action(&mut st, "sms:focus_body"));
        assert!(!st.sms_focus_to);

        // IME cycle rotates EN -> বাংলা -> হিন্দি -> EN.
        st.sim_ime_lang = 0;
        assert!(handle_action(&mut st, "ime:cycle"));
        assert_eq!(st.sim_ime_lang, 1);
        assert!(handle_action(&mut st, "ime:cycle"));
        assert_eq!(st.sim_ime_lang, 2);
        assert!(handle_action(&mut st, "ime:cycle"));
        assert_eq!(st.sim_ime_lang, 0);

        // Back exits composing before leaving AppMessages.
        st.screen = Screen::AppMessages;
        st.sms_composing = true;
        assert!(handle_action(&mut st, "back"));
        assert!(!st.sms_composing);
        assert_eq!(st.screen, Screen::AppMessages);

        // Note editor controls & focus toggles.
        st.screen = Screen::AppNotes;
        st.notes_editing = true;
        st.notes_editing_title = true;
        let note_ids: Vec<String> = {
            let mut p = FramePainter::new(
                &mut buf,
                SCREEN_WIDTH,
                SCREEN_HEIGHT,
                &fonts,
                Palette::Light,
            );
            render_app_notes(&mut p, &st);
            p.buttons.iter().map(|b| b.id.clone()).collect()
        };
        for expected in [
            "note:cancel",
            "ime:cycle",
            "note:focus_title",
            "note:focus_body",
            "note:save",
        ] {
            assert!(
                note_ids.iter().any(|id| id == expected),
                "missing {expected}"
            );
        }
        assert!(handle_action(&mut st, "note:focus_body"));
        assert!(!st.notes_editing_title);
        assert!(handle_action(&mut st, "note:focus_title"));
        assert!(st.notes_editing_title);
        assert!(handle_action(&mut st, "gesture:back"));
        assert!(!st.notes_editing);
        assert_eq!(st.screen, Screen::AppNotes);
    }

    #[test]
    fn browser_omni_registered_when_page_open_and_android_uses_theme_panel() {
        let fonts = FontEngine::load();
        let mut st = SimState::new();
        st.screen = Screen::AppBrowser;
        st.browser_page_open = true;
        st.browser_url =
            "https://example.org/very/long/path/that/must/not/collide/with/close".into();
        st.browser_title = "Example Page".into();
        st.browser_is_editing_url = true;
        st.browser_url_input = st.browser_url.clone();

        let mut buf = vec![0u32; SCREEN_WIDTH * SCREEN_HEIGHT];
        let ids: Vec<(String, i16, i16, u16, u16)> = {
            let mut p = FramePainter::new(
                &mut buf,
                SCREEN_WIDTH,
                SCREEN_HEIGHT,
                &fonts,
                Palette::Light,
            );
            render_app_browser(&mut p, &st);
            p.buttons
                .iter()
                .map(|b| (b.id.clone(), b.x, b.y, b.w, b.h))
                .collect()
        };
        let omni = ids
            .iter()
            .find(|(id, _, _, _, _)| id == "browser:omni")
            .expect("browser:omni missing");
        // Back is a history control now, so the omnibar starts right after it
        // and stops before the close button (342). No forward control exists
        // until the engine says there is somewhere to go forward to.
        assert_eq!((omni.1, omni.2, omni.3, omni.4), (44, 40, 298, 42));
        assert!(ids.iter().any(|(id, _, y, _, _)| id == "browser:back"));
        // The bottom bar always offers forward; the *top* bar only adds a
        // forward chevron when the engine reports forward history.
        assert!(!ids
            .iter()
            .any(|(id, _, y, _, _)| id == "browser:forward" && *y == 40));
        assert!(ids
            .iter()
            .any(|(id, _, y, _, _)| id == "browser:close" && *y == 40));
        assert!(ids
            .iter()
            .any(|(id, _, y, _, _)| id == "browser:reload" && *y >= 714));
        assert!(ids
            .iter()
            .any(|(id, _, y, _, _)| id == "browser:save" && *y >= 714));

        // With real history available the forward chevron appears and the
        // omnibar moves right instead of overlapping it.
        st.browser_can_back = true;
        st.browser_can_forward = true;
        let ids: Vec<(String, i16, i16, u16, u16)> = {
            let mut p = FramePainter::new(
                &mut buf,
                SCREEN_WIDTH,
                SCREEN_HEIGHT,
                &fonts,
                Palette::Light,
            );
            render_app_browser(&mut p, &st);
            p.buttons
                .iter()
                .map(|b| (b.id.clone(), b.x, b.y, b.w, b.h))
                .collect()
        };
        let omni = ids
            .iter()
            .find(|(id, _, _, _, _)| id == "browser:omni")
            .expect("browser:omni missing");
        assert_eq!((omni.1, omni.3), (76, 266));
        assert!(ids
            .iter()
            .any(|(id, _, y, _, _)| id == "browser:forward" && *y == 40));

        // Android runtime view uses theme tile colors across Light/Dark/Amoled.
        st.screen = Screen::AppAndroid;
        st.android_running_app = Some(0);
        for pal in [Palette::Light, Palette::Dark, Palette::Amoled] {
            buf.fill(0);
            let mut p = FramePainter::new(&mut buf, SCREEN_WIDTH, SCREEN_HEIGHT, &fonts, pal);
            render_app_android(&mut p, &st);
            let sample = buf[200 * SCREEN_WIDTH + 40];
            assert_eq!(sample, ui::t(pal).tile, "expected theme tile for {:?}", pal);
        }
    }

    #[test]
    fn wrap_text_never_exceeds_card_width() {
        let fonts = FontEngine::load();
        let mut buf = vec![0u32; SCREEN_WIDTH * SCREEN_HEIGHT];
        let p = FramePainter::new(&mut buf, SCREEN_WIDTH, SCREEN_HEIGHT, &fonts, Palette::Dark);
        let max_w = CARD_W as i16 - 36;
        let sample = "অনুরণ ওএস নেটিভ বাংলা এবং ইংরেজি টেক্সট র‍্যাপিং পরীক্ষা করছি। \
                      supercalifragilisticexpialidociousunbrokenlongtokenwithoutspaces1234567890";
        let lines = wrap_text(&p, sample, 13.5, false, max_w);
        assert!(lines.len() >= 2);
        for line in &lines {
            assert!(
                text_w(&p, 13.5, line, false) <= max_w,
                "wrapped line exceeded max_w: {:?}",
                line
            );
        }
    }

    #[test]
    fn touch_keyboard_renders_and_handles_all_keys_and_resets_on_exit() {
        let fonts = FontEngine::load();
        let mut st = SimState::new();
        st.screen = Screen::AppNotes;
        st.notes_editing = true;
        st.notes_editing_title = false;
        st.notes_edit_content.clear();
        st.notes_cursor_pos = 0;

        assert!(!st.show_touch_kbd);
        assert!(handle_action(&mut st, "kbd:toggle"));
        assert!(st.show_touch_kbd);

        let mut buf = vec![0u32; SCREEN_WIDTH * SCREEN_HEIGHT];
        let kbd_ids: Vec<String> = {
            let mut p =
                FramePainter::new(&mut buf, SCREEN_WIDTH, SCREEN_HEIGHT, &fonts, Palette::Dark);
            render_app_notes(&mut p, &st);
            p.buttons.iter().map(|b| b.id.clone()).collect()
        };
        for expected in [
            "kbd:toggle",
            "kbd:sym",
            "ime:cycle",
            "kbd:space",
            "kbd:enter",
            "kbd:hide",
            "kbd:bksp",
            "kbd:ch:a",
        ] {
            assert!(
                kbd_ids.iter().any(|id| id == expected),
                "missing {expected}"
            );
        }
        // Every rendered control must be handled without modifying exit flow before checking
        for id in &kbd_ids {
            if id == "note:cancel" || id == "note:save" || id == "kbd:hide" || id == "kbd:toggle" {
                continue;
            }
            assert!(
                handle_action(&mut st, id),
                "unhandled keyboard/note id {id}"
            );
        }

        // Toggle symbol layout and verify symbol keys render & work
        st.kbd_symbols = false;
        assert!(handle_action(&mut st, "kbd:sym"));
        assert!(st.kbd_symbols);
        let sym_ids: Vec<String> = {
            let mut p = FramePainter::new(
                &mut buf,
                SCREEN_WIDTH,
                SCREEN_HEIGHT,
                &fonts,
                Palette::Light,
            );
            render_touch_keyboard(&mut p, &st);
            p.buttons.iter().map(|b| b.id.clone()).collect()
        };
        assert!(sym_ids.iter().any(|id| id == "kbd:ch:@"));
        assert!(sym_ids.iter().any(|id| id == "kbd:ch:/"));

        // IME commit via kbd:space in Bengali mode
        st.notes_edit_content.clear();
        st.notes_cursor_pos = 0;
        st.sim_ime_lang = 1;
        for ch in ["k", "o", "l", "k", "a", "t", "a"] {
            assert!(handle_action(&mut st, &format!("kbd:ch:{ch}")));
        }
        assert!(handle_action(&mut st, "kbd:space"));
        assert_eq!(st.notes_edit_content, "কলকাতা ");

        // Leaving edit mode hides touch keyboard
        assert!(handle_action(&mut st, "note:cancel"));
        assert!(!st.show_touch_kbd);
        assert!(!st.notes_editing);

        st.show_touch_kbd = true;
        assert!(handle_action(&mut st, "gesture:home"));
        assert!(!st.show_touch_kbd);
    }

    #[test]
    fn lockscreen_emergency_112_bypass_and_services_cap_passkey() {
        let fonts = FontEngine::load();
        let mut st = SimState::new();
        st.screen = Screen::Lockscreen;

        let mut buf = vec![0u32; SCREEN_WIDTH * SCREEN_HEIGHT];
        let lock_ids: Vec<String> = {
            let mut p =
                FramePainter::new(&mut buf, SCREEN_WIDTH, SCREEN_HEIGHT, &fonts, Palette::Dark);
            screens::render_lockscreen(&mut p, &st);
            p.buttons.iter().map(|b| b.id.clone()).collect()
        };
        assert!(lock_ids.iter().any(|id| id == "lock:emergency"));
        assert!(lock_ids.iter().any(|id| id == "lock:pin_hint"));

        // Notification tap on lockscreen still refuses unlock
        assert!(handle_action(&mut st, "lock:notif_hint"));
        assert_eq!(st.screen, Screen::Lockscreen);

        // Emergency 112 pill switches directly to dialer with "112" and tab 0
        st.phone_tab = 2;
        assert!(handle_action(&mut st, "lock:emergency"));
        assert_eq!(st.screen, Screen::AppPhone);
        assert_eq!(st.dial_number, "112");
        assert_eq!(st.phone_tab, 0);
        assert!(st.toast_msg.contains("[SIMULATED]"));

        // Services Hub CAP 1.2 probe & SHA-256 Passkey preview
        st.screen = Screen::AppServices;
        let svc_ids: Vec<String> = {
            let mut p = FramePainter::new(
                &mut buf,
                SCREEN_WIDTH,
                SCREEN_HEIGHT,
                &fonts,
                Palette::Light,
            );
            render_app_services(&mut p, &st);
            p.buttons.iter().map(|b| b.id.clone()).collect()
        };
        assert!(svc_ids.iter().any(|id| id == "svc:cap_probe"));
        assert!(svc_ids.iter().any(|id| id == "svc:passkey_enroll"));

        assert!(handle_action(&mut st, "svc:cap_probe"));
        assert!(st.alert_cap_summary.contains("CAP ১.২"));
        assert!(st.alert_cap_summary.contains("Cyclone Advisory"));
        assert!(st.alert_cap_summary.contains("[SIMULATED]"));

        assert!(!st.passkey_enrolled);
        assert!(handle_action(&mut st, "svc:passkey_enroll"));
        assert!(st.passkey_enrolled);
        assert!(st.passkey_sig_preview.contains("SHA-256"));
        assert!(st.passkey_sig_preview.contains("[SIMULATED]"));
        assert!(handle_action(&mut st, "svc:passkey_enroll"));
        assert!(!st.passkey_enrolled);
        assert!(st.passkey_sig_preview.is_empty());
    }

    #[test]
    fn calc_ac_backspace_and_fn_clean_zero() {
        let mut st = SimState::new();
        st.screen = Screen::AppCalculator;
        st.calc_expr = "০".into();
        st.calc_result.clear();

        // calc:fn2 ("√(") replaces default "০" cleanly rather than "০√("
        assert!(handle_action(&mut st, "calc:fn2"));
        assert_eq!(st.calc_expr, "√(");
        assert!(handle_action(&mut st, "calc:key১"));
        assert!(handle_action(&mut st, "calc:key৬"));
        assert!(handle_action(&mut st, "calc:key)"));
        assert!(handle_action(&mut st, "calc:key="));
        assert_eq!(st.calc_result, "৪");

        // Backspace trims one char at a time and falls back to "০"
        assert!(handle_action(&mut st, "calc:key⌫"));
        assert_eq!(st.calc_expr, "√(১৬");
        assert!(st.calc_result.is_empty());

        // AC resets expression and result
        assert!(handle_action(&mut st, "calc:keyAC"));
        assert_eq!(st.calc_expr, "০");
        assert!(st.calc_result.is_empty());
        assert!(handle_action(&mut st, "calc:key⌫"));
        assert_eq!(st.calc_expr, "০");
    }

    #[test]
    fn non_shifting_placeholder_across_blink_ticks() {
        let fonts = FontEngine::load();
        let mut st = SimState::new();
        st.screen = Screen::AppNotes;
        st.notes_editing = true;
        st.notes_editing_title = true;
        st.notes_edit_title.clear();
        st.notes_edit_content.clear();

        let mut buf_on = vec![0u32; SCREEN_WIDTH * SCREEN_HEIGHT];
        let mut buf_off = vec![0u32; SCREEN_WIDTH * SCREEN_HEIGHT];

        st.term_cursor_ticks = 0; // caret ON
        {
            let mut p = FramePainter::new(
                &mut buf_on,
                SCREEN_WIDTH,
                SCREEN_HEIGHT,
                &fonts,
                Palette::Light,
            );
            render_app_notes(&mut p, &st);
        }
        st.term_cursor_ticks = 25; // caret OFF
        {
            let mut p = FramePainter::new(
                &mut buf_off,
                SCREEN_WIDTH,
                SCREEN_HEIGHT,
                &fonts,
                Palette::Light,
            );
            render_app_notes(&mut p, &st);
        }

        // Title placeholder sits at x >= MARGIN + 18 (34), y = 117..134; pixels must not shift.
        let text_x = (MARGIN + 18) as usize;
        for y in 115..136 {
            assert_eq!(
                &buf_on[y * SCREEN_WIDTH + text_x..y * SCREEN_WIDTH + 300],
                &buf_off[y * SCREEN_WIDTH + text_x..y * SCREEN_WIDTH + 300],
                "title placeholder shifted at row {y}"
            );
        }
        // Caret at text_x - 4 (30..32) must toggle between frames.
        let caret_diff = (118..134).any(|y| {
            buf_on[y * SCREEN_WIDTH + (text_x - 4)] != buf_off[y * SCREEN_WIDTH + (text_x - 4)]
        });
        assert!(caret_diff, "expected 2px caret bar to blink at text_x - 4");

        // Also check multiline body placeholder when body is focused.
        st.notes_editing_title = false;
        buf_on.fill(0);
        buf_off.fill(0);
        st.term_cursor_ticks = 0;
        {
            let mut p = FramePainter::new(
                &mut buf_on,
                SCREEN_WIDTH,
                SCREEN_HEIGHT,
                &fonts,
                Palette::Dark,
            );
            render_app_notes(&mut p, &st);
        }
        st.term_cursor_ticks = 25;
        {
            let mut p = FramePainter::new(
                &mut buf_off,
                SCREEN_WIDTH,
                SCREEN_HEIGHT,
                &fonts,
                Palette::Dark,
            );
            render_app_notes(&mut p, &st);
        }
        for y in 174..194 {
            assert_eq!(
                &buf_on[y * SCREEN_WIDTH + text_x..y * SCREEN_WIDTH + 300],
                &buf_off[y * SCREEN_WIDTH + text_x..y * SCREEN_WIDTH + 300],
                "body placeholder shifted at row {y}"
            );
        }
    }

    #[test]
    fn bengali_touch_keyboard_keys_kar_bar_and_bnpage_commit() {
        let fonts = FontEngine::load();
        let mut st = SimState::new();
        st.screen = Screen::AppNotes;
        st.notes_editing = true;
        st.notes_editing_title = false;
        st.notes_edit_content.clear();
        st.notes_cursor_pos = 0;
        st.show_touch_kbd = true;
        st.sim_ime_lang = 1;
        st.kbd_bn_page = 0;
        st.kbd_symbols = false;

        let mut buf = vec![0u32; SCREEN_WIDTH * SCREEN_HEIGHT];
        let collect_kbd = |st: &SimState, buf: &mut [u32]| -> Vec<String> {
            let mut p = FramePainter::new(buf, SCREEN_WIDTH, SCREEN_HEIGHT, &fonts, Palette::Dark);
            render_touch_keyboard(&mut p, st);
            p.buttons.iter().map(|b| b.id.clone()).collect()
        };

        // Page 0: direct Bengali vowels/consonants + 10 কার pills + kbd:bnpage
        let p0 = collect_kbd(&st, &mut buf);
        for id in ["kbd:ch:অ", "kbd:ch:ক", "kbd:ch:া", "kbd:ch:ি", "kbd:bnpage"] {
            assert!(p0.iter().any(|b| b == id), "page 0 missing {id}");
        }
        assert!(handle_action(&mut st, "kbd:ch:ক"));
        assert!(handle_action(&mut st, "kbd:ch:া"));
        assert_eq!(st.notes_edit_content, "কা");

        // Page 1: remaining Bengali letters
        assert!(handle_action(&mut st, "kbd:bnpage"));
        assert_eq!(st.kbd_bn_page, 1);
        let p1 = collect_kbd(&st, &mut buf);
        for id in ["kbd:ch:ঈ", "kbd:ch:য", "kbd:ch:ং", "kbd:bnpage"] {
            assert!(p1.iter().any(|b| b == id), "page 1 missing {id}");
        }

        // Page 2: Phonetic QWERTY + live preview candidate pill kbd:commit
        assert!(handle_action(&mut st, "kbd:bnpage"));
        assert_eq!(st.kbd_bn_page, 2);
        let p2 = collect_kbd(&st, &mut buf);
        assert!(p2.iter().any(|b| b == "kbd:ch:a"));
        assert!(p2.iter().any(|b| b == "kbd:ch:m"));
        assert!(p2.iter().any(|b| b == "kbd:ch:i"));

        st.notes_edit_content.clear();
        st.notes_cursor_pos = 0;
        for ch in ["a", "m", "i"] {
            assert!(handle_action(&mut st, &format!("kbd:ch:{ch}")));
        }
        let preview = st.ime_live_preview();
        assert_eq!(preview, Some(("ami".into(), "আমি".into())));
        let p2_cand = collect_kbd(&st, &mut buf);
        assert!(p2_cand.iter().any(|b| b == "kbd:commit"));
        assert!(handle_action(&mut st, "kbd:commit"));
        assert_eq!(st.notes_edit_content, "আমি");

        // Third tap cycles back to page 0
        assert!(handle_action(&mut st, "kbd:bnpage"));
        assert_eq!(st.kbd_bn_page, 0);
    }
}
