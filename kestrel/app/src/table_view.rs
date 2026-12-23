//! A table drawn from Kestrel's events, as app/tableview.cpp draws it (and the web app): the seats around an oval
//! (practice and 9-max tables) or two seats (heads-up), the cards, stacks, bets and the pot, the board, and each
//! seat's last action. The same proportions: everything scales with the drawing's size.

use std::collections::HashMap;
use std::f64::consts::PI;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Shape, Stroke, Vec2,
};
use serde_json::Value;

use crate::theme::{hex, palette};
use crate::util::{arr, bb_text, num, string};

const STREETS: [&str; 4] = ["Pre-flop", "Flop", "Turn", "River"];

/// four-colour cards, as the web app: spades slate, hearts red, diamonds blue, clubs green
fn suit_color(s: char, dark: bool) -> Color32 {
    match s.to_ascii_lowercase() {
        'h' => hex(if dark { 0xEF4444 } else { 0xDC2626 }),
        'd' => hex(if dark { 0x3B82F6 } else { 0x2563EB }),
        'c' => hex(if dark { 0x22C55E } else { 0x16A34A }),
        _ => hex(0x0F172A),
    }
}

/// a suit drawn as shapes (no font needs its symbol), centred on c, about `size` tall
pub fn draw_suit(p: &egui::Painter, c: Pos2, size: f32, suit: char, col: Color32) {
    let at = |x: f32, y: f32| Pos2::new(c.x + x * size, c.y + y * size);
    let tri = |a: Pos2, b: Pos2, d: Pos2| Shape::convex_polygon(vec![a, b, d], col, Stroke::NONE);
    match suit.to_ascii_lowercase() {
        'd' => {
            p.add(Shape::convex_polygon(
                vec![at(0.0, -0.5), at(0.36, 0.0), at(0.0, 0.5), at(-0.36, 0.0)],
                col,
                Stroke::NONE,
            ));
        }
        'h' => {
            p.circle_filled(at(-0.22, -0.16), 0.25 * size, col);
            p.circle_filled(at(0.22, -0.16), 0.25 * size, col);
            p.add(tri(at(-0.46, -0.06), at(0.46, -0.06), at(0.0, 0.48)));
        }
        'c' => {
            p.circle_filled(at(0.0, -0.24), 0.2 * size, col);
            p.circle_filled(at(-0.23, 0.07), 0.2 * size, col);
            p.circle_filled(at(0.23, 0.07), 0.2 * size, col);
            p.add(tri(at(0.0, -0.05), at(-0.16, 0.5), at(0.16, 0.5)));
        }
        _ => {
            p.circle_filled(at(-0.22, 0.1), 0.24 * size, col);
            p.circle_filled(at(0.22, 0.1), 0.24 * size, col);
            p.add(tri(at(-0.45, 0.02), at(0.45, 0.02), at(0.0, -0.5)));
            p.add(tri(at(0.0, 0.05), at(-0.16, 0.5), at(0.16, 0.5)));
        }
    }
}

fn is_card(c: &str) -> bool {
    let b: Vec<char> = c.chars().collect();
    b.len() == 2
        && "23456789TJQKA".contains(b[0].to_ascii_uppercase())
        && "shdc".contains(b[1].to_ascii_lowercase())
}

fn radius(r: f32) -> CornerRadius {
    CornerRadius::same(r.clamp(0.0, 255.0) as u8)
}

fn draw_card(p: &egui::Painter, r: Rect, c: &str, dark: bool) {
    let cr = radius(r.width() * 0.12);
    if !is_card(c) {
        // a face-down card
        p.rect_filled(r, cr, hex(if dark { 0x1F2433 } else { 0xCBD5E1 }));
        let inner = r.shrink2(Vec2::new(r.width() * 0.18, r.height() * 0.14));
        p.rect_filled(inner, 3, hex(0xF97316).gamma_multiply(0.35));
        return;
    }
    p.rect_filled(r, cr, hex(0xF8FAFC));
    let ch: Vec<char> = c.chars().collect();
    let col = suit_color(ch[1], dark);
    let rank = if ch[0].eq_ignore_ascii_case(&'t') {
        "10".to_string()
    } else {
        ch[0].to_ascii_uppercase().to_string()
    };
    p.text(
        Pos2::new(r.center().x, r.top() + r.height() * 0.06),
        Align2::CENTER_TOP,
        rank,
        FontId::proportional((r.height() * 0.36).max(1.0)),
        col,
    );
    draw_suit(
        p,
        Pos2::new(r.center().x, r.bottom() - r.height() * 0.27),
        r.height() * 0.34,
        ch[1],
        col,
    );
}

/// a rounded rectangle whose corner radius is half its height (Qt's drawRoundedRect(oval, h/2, h/2)), at any size
fn stadium(r: Rect, fill: Color32, stroke: Stroke) -> Shape {
    let rad = r.height().min(r.width()) / 2.0;
    let (cl, cr) = (
        Pos2::new(r.left() + rad, r.center().y),
        Pos2::new(r.right() - rad, r.center().y),
    );
    let mut pts = vec![];
    let n = 48;
    for k in 0..=n {
        let a = -PI / 2.0 + PI * k as f64 / n as f64;
        pts.push(Pos2::new(
            cr.x + rad * a.cos() as f32,
            cr.y + rad * a.sin() as f32,
        ));
    }
    for k in 0..=n {
        let a = PI / 2.0 + PI * k as f64 / n as f64;
        pts.push(Pos2::new(
            cl.x + rad * a.cos() as f32,
            cl.y + rad * a.sin() as f32,
        ));
    }
    Shape::convex_polygon(pts, fill, stroke)
}

#[derive(Default, Clone)]
struct Seat {
    seat: i64,
    name: String,
    pos: String,
    said: String,
    result: String,
    hud: String,
    stack: f64,
    icm: f64,
    inn: f64,
    bounty: f64,
    hole: Vec<String>,
    folded: bool,
    you: bool,
    acting: bool,
    win: bool,
}

/// draws e (an event or a state) into the space given; true when it was clicked
pub fn table_view(
    ui: &mut egui::Ui,
    e: &Value,
    dark: bool,
    compact: bool,
    size: Vec2,
) -> egui::Response {
    let (resp, p) = ui.allocate_painter(size, Sense::click());
    let pal = palette(dark);
    let r = resp.rect.shrink(4.0);
    let u = (r.width() / 900.0).min(r.height() / 560.0); // scale everything with the drawing

    // the felt
    let oval = Rect::from_min_size(
        Pos2::new(r.left() + r.width() * 0.12, r.top() + r.height() * 0.16),
        Vec2::new(r.width() * 0.76, r.height() * 0.66),
    );
    let (felt, felt_line) = if dark {
        (hex(0x0F1A17), hex(0x1C2B26))
    } else {
        (hex(0xEAF3EF), hex(0xD3E4DC))
    };
    p.add(stadium(
        oval,
        felt,
        Stroke::new((3.0 * u).max(1.0), felt_line),
    ));

    let empty = e.as_object().is_none_or(|o| o.is_empty());
    let kind = string(e, "type");
    let done = kind == "practice_hand" || kind == "hand";

    // the label: street, hand, level
    {
        // a heads-up decision has no street, only the ACPC action, whose streets are split by '/'
        let st = if e.get("street").is_some() {
            num(e, "street", 0.0).clamp(0.0, 3.0) as usize
        } else {
            string(e, "action").matches('/').count().min(3)
        };
        let mut label = if done {
            if e["showdown"].as_bool().unwrap_or(false) {
                "SHOWDOWN".to_string()
            } else {
                "HAND OVER".to_string()
            }
        } else {
            STREETS[st].to_uppercase()
        };
        if let Some(h) = e.get("hand") {
            label += &format!(" · HAND {}", crate::util::variant(h));
        }
        if e.get("level").is_some() {
            label += &format!(" · LEVEL {}", num(e, "level", 0.0) as i64);
        }
        if empty {
            label = "WAITING FOR THE FIRST HAND".into();
        }
        p.text(
            Pos2::new(r.left() + 8.0 * u, r.top() + 4.0 * u),
            Align2::LEFT_TOP,
            label,
            FontId::proportional((12.0 * u + 2.0).floor().max(9.0)),
            pal.muted,
        );
    }

    // the seats
    let mut seats: Vec<Seat> = vec![];
    let mut last: HashMap<String, String> = HashMap::new(); // a seat's last action this hand, from the log
    for x in arr(e, "log") {
        last.insert(string(x, "name"), string(x, "action"));
    }
    let mut results: HashMap<String, Value> = HashMap::new();
    for x in arr(e, "results") {
        results.insert(string(x, "name"), x.clone());
    }
    let actor = if done {
        -1
    } else {
        e.get("actor").and_then(Value::as_i64).unwrap_or(-1)
    };
    if e.get("seats").is_some() || e.get("results").is_some() {
        let list = if done && e.get("results").is_some() {
            arr(e, "results")
        } else {
            arr(e, "seats")
        };
        for s in list {
            let opt = |k: &str| match s.get(k) {
                Some(v) if !v.is_null() => v.as_f64().unwrap_or(0.0),
                _ => -1.0,
            };
            let mut x = Seat {
                seat: num(s, "seat", 0.0) as i64,
                name: string(s, "name"),
                pos: string(s, "pos"),
                stack: opt("stack_bb"),
                icm: opt("icm"),
                inn: num(s, "in_bb", 0.0),
                bounty: num(s, "bounty", 0.0),
                hud: string(s, "hud"),
                folded: s["folded"].as_bool().unwrap_or(false),
                you: s["you"].as_bool().unwrap_or(false),
                hole: arr(s, "hole")
                    .iter()
                    .map(|c| c.as_str().unwrap_or("").to_string())
                    .collect(),
                ..Default::default()
            };
            x.acting = x.seat == actor;
            x.said = last.get(&x.name).cloned().unwrap_or_default();
            if done {
                if let Some(res) = results.get(&x.name) {
                    let rr = num(res, "result_bb", 0.0);
                    x.result = format!("{}{} bb", if rr >= 0.0 { "+" } else { "" }, bb_text(rr));
                    x.win = rr > 0.0;
                }
            }
            seats.push(x);
        }
    } else if !empty {
        // heads-up: the platform's two seats (pos 1: we are the button)
        let big = num(e, "big", 100.0);
        let pos = num(e, "pos", 0.0) as i64;
        let mut them = Seat {
            seat: 0,
            name: "Opponent".into(),
            stack: -1.0,
            icm: -1.0,
            ..Default::default()
        };
        let mut me = Seat {
            seat: 1,
            name: "Kestrel".into(),
            stack: -1.0,
            icm: -1.0,
            you: true,
            ..Default::default()
        };
        me.pos = if pos == 1 { "BTN" } else { "BB" }.into();
        them.pos = if pos == 1 { "BB" } else { "BTN" }.into();
        if e.get("my_stack").is_some() {
            me.stack = num(e, "my_stack", 0.0) / big;
        }
        if e.get("their_stack").is_some() {
            them.stack = num(e, "their_stack", 0.0) / big;
        }
        me.inn = num(e, "my_bet", 0.0) / big;
        them.inn = num(e, "their_bet", 0.0) / big;
        me.hole = arr(e, "hole")
            .iter()
            .map(|c| c.as_str().unwrap_or("").to_string())
            .collect();
        them.hole = arr(e, "their_hole")
            .iter()
            .map(|c| c.as_str().unwrap_or("").to_string())
            .collect();
        if done {
            let rr = num(e, "result_bb", 0.0);
            me.result = format!("{}{} bb", if rr >= 0.0 { "+" } else { "" }, bb_text(rr));
            me.win = rr > 0.0;
        }
        seats = vec![them, me];
    }
    let mut order: Vec<i64> = seats.iter().map(|s| s.seat).collect();
    order.sort();
    let n = order.len();
    for s in &seats {
        let k = if n > 0 {
            (order.iter().position(|&x| x == s.seat).unwrap_or(0) + 1) % n
        } else {
            0
        };
        let mut a = PI / 2.0 + k as f64 * 2.0 * PI / n.max(1) as f64;
        if n == 2 {
            a = if s.you { PI / 2.0 } else { -PI / 2.0 }; // heads-up: us at the bottom
        }
        let c = Pos2::new(
            r.left() + r.width() * (0.5 + 0.41 * a.cos() as f32),
            r.top() + r.height() * (0.52 + 0.38 * a.sin() as f32),
        );
        let w = 150.0 * u + 30.0;
        let h = (if compact {
            70.0
        } else if s.hud.is_empty() {
            104.0
        } else {
            116.0
        }) * u
            + 26.0;
        let mut b = Rect::from_center_size(c, Vec2::new(w, h));
        // inside the frame, below the label
        let top = r.top() + 22.0 * u + 8.0;
        if b.bottom() > r.bottom() {
            b = b.translate(Vec2::new(0.0, r.bottom() - b.bottom()));
        }
        if b.top() < top {
            b = b.translate(Vec2::new(0.0, top - b.top()));
        }
        if b.left() < r.left() {
            b = b.translate(Vec2::new(r.left() - b.left(), 0.0));
        }
        if b.right() > r.right() {
            b = b.translate(Vec2::new(r.right() - b.right(), 0.0));
        }
        let mut sp = p.clone();
        sp.set_opacity(if s.folded && !done { 0.45 } else { 1.0 });
        let edge = if s.acting {
            pal.accent
        } else if s.you {
            pal.accent2
        } else {
            pal.line
        };
        let cr = radius(10.0 * u + 3.0);
        sp.rect_filled(b, cr, pal.panel);
        sp.rect_stroke(
            b,
            cr,
            Stroke::new(if s.acting { 2.0 } else { 1.0 }, edge),
            egui::StrokeKind::Inside,
        );
        let line_top = b.top() + 4.0 * u + 2.0;
        let name_font = FontId::proportional((13.0 * u + 3.0).floor().max(9.0));
        sp.text(
            Pos2::new(b.center().x, line_top),
            Align2::CENTER_TOP,
            &s.name,
            name_font,
            pal.text,
        );
        let small = FontId::proportional((11.0 * u + 2.0).floor().max(8.0));
        let mut meta = s.pos.clone();
        if s.stack >= 0.0 {
            meta += &format!(" · {} bb", bb_text(s.stack));
        }
        if s.icm >= 0.0 && !compact {
            meta += &format!(" · ICM {:.1}%", 100.0 * s.icm);
        }
        if s.bounty > 0.0 {
            meta += &format!(" · bounty {:.1}%", 100.0 * s.bounty);
        }
        sp.text(
            Pos2::new(b.center().x, line_top + 17.0 * u + 4.0),
            Align2::CENTER_TOP,
            meta,
            small.clone(),
            pal.muted,
        );
        if !s.hud.is_empty() && !compact {
            // VPIP / pre-flop raise / 3-bet, % · hands seen
            sp.text(
                Pos2::new(b.center().x, line_top + 31.0 * u + 6.0),
                Align2::CENTER_TOP,
                &s.hud,
                small.clone(),
                pal.accent2,
            );
        }
        if !compact {
            let ch = 38.0 * u + 8.0;
            let cw = ch * 0.7;
            let y = b.top() + (if s.hud.is_empty() { 40.0 } else { 52.0 }) * u + 12.0;
            let c1 = Rect::from_min_size(Pos2::new(b.center().x - cw - 2.0, y), Vec2::new(cw, ch));
            let c2 = c1.translate(Vec2::new(cw + 4.0, 0.0));
            if !s.hole.is_empty() {
                draw_card(&sp, c1, s.hole.first().map_or("", String::as_str), dark);
                draw_card(&sp, c2, s.hole.get(1).map_or("", String::as_str), dark);
            } else if !s.folded {
                draw_card(&sp, c1, "", dark);
                draw_card(&sp, c2, "", dark);
            }
        }
        let said = if !s.result.is_empty() {
            s.result.clone()
        } else if !s.said.is_empty() {
            s.said.clone()
        } else if s.inn > 0.0 {
            format!("in {}", bb_text(s.inn))
        } else {
            String::new()
        };
        let col = if !s.result.is_empty() {
            if s.win {
                pal.win
            } else {
                pal.loss
            }
        } else {
            pal.accent2
        };
        sp.text(
            Pos2::new(b.center().x, b.bottom() - 3.0 * u - 1.0),
            Align2::CENTER_BOTTOM,
            said,
            small,
            col,
        );
    }

    // the board and the pot
    let ch = (if compact { 34.0 } else { 64.0 }) * u + 10.0;
    let cw = ch * 0.7;
    let gap = 6.0 * u + 2.0;
    let board: Vec<String> = arr(e, "board")
        .iter()
        .map(|c| c.as_str().unwrap_or("").to_string())
        .collect();
    let x0 = oval.center().x - (5.0 * cw + 4.0 * gap) / 2.0;
    let y0 = oval.center().y - ch / 2.0 - 8.0 * u;
    for k in 0..5 {
        let cr = Rect::from_min_size(Pos2::new(x0 + k as f32 * (cw + gap), y0), Vec2::new(cw, ch));
        if k < board.len() {
            draw_card(&p, cr, &board[k], dark);
        } else {
            let pts = [
                cr.left_top(),
                cr.right_top(),
                cr.right_bottom(),
                cr.left_bottom(),
                cr.left_top(),
            ];
            p.extend(Shape::dashed_line(
                &pts,
                Stroke::new(1.0, felt_line),
                4.0,
                3.0,
            ));
        }
    }
    let pot = if e.get("pot_bb").is_some() {
        num(e, "pot_bb", 0.0)
    } else if e.get("pot").is_some() {
        num(e, "pot", 0.0) / num(e, "big", 100.0)
    } else {
        -1.0
    };
    if pot >= 0.0 && !done {
        p.text(
            Pos2::new(oval.center().x, y0 + ch + 6.0 * u),
            Align2::CENTER_TOP,
            format!("pot {} bb", bb_text(pot)),
            FontId::proportional((14.0 * u + 3.0).floor().max(9.0)),
            pal.muted,
        );
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// draws e headless at a size; the shapes it painted
    fn draw(e: &Value, compact: bool, size: Vec2) -> usize {
        let ctx = egui::Context::default();
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            table_view(ui, e, false, compact, size);
            table_view(ui, e, true, compact, size);
        });
        out.shapes.len()
    }

    #[test]
    fn draws_every_kind_of_event_without_panicking() {
        let seat = |k: i64, you: bool| {
            json!({"seat": k, "name": format!("P{k}"), "pos": "BTN", "stack_bb": 20.5, "icm": 0.12, "in_bb": 1,
                   "hole": if you { json!(["Ah", "Td"]) } else { json!([]) }, "you": you, "hud": "22/18/6 · 40"})
        };
        let events = [
            json!(null),
            json!({}),
            // heads-up, as a platform session reports it
            json!({"type": "decision", "big": 100, "pos": 1, "my_stack": 19800, "their_stack": 19900, "my_bet": 100,
                   "their_bet": 200, "hole": ["Kd", "8h"], "board": ["7h", "4s", "4h"], "pot": 300}),
            json!({"type": "hand", "big": 100, "pos": 0, "hole": ["Kd", "8h"], "their_hole": ["2c", "2d"],
                   "result_bb": -2.5, "board": ["7h", "4s", "4h", "Td", "As"], "showdown": true}),
            // a 9-handed table mid-hand, and a practice hand over
            json!({"type": "practice_your_turn", "hand": 12, "level": 3, "street": 1, "actor": 2, "pot_bb": 7.5,
                   "seats": (1..=9).map(|k| seat(k, k == 2)).collect::<Vec<_>>(), "board": ["7h", "4s", "4h"],
                   "log": [{"street": 0, "name": "P1", "action": "raise to 2.5"}]}),
            json!({"type": "practice_hand", "results": [{"seat": 1, "name": "P1", "result_bb": 3},
                   {"seat": 2, "name": "P2", "result_bb": -3, "you": true, "hole": ["Ah", "Td"]}]}),
            // wrong types and junk cards: drawn as missing, never a panic
            json!({"seats": [{"seat": "x", "stack_bb": "big", "hole": ["Zz", 5]}], "board": [1, "Xx"], "street": 99}),
        ];
        for e in &events {
            for compact in [false, true] {
                for size in [
                    Vec2::new(900.0, 560.0),
                    Vec2::new(120.0, 80.0),
                    Vec2::new(0.0, 0.0),
                ] {
                    assert!(draw(e, compact, size) > 0, "nothing drawn for {e}");
                }
            }
        }
    }

    /// the text drawn for e
    fn texts(e: &Value) -> Vec<String> {
        let ctx = egui::Context::default();
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            table_view(ui, e, false, false, Vec2::new(900.0, 560.0));
        });
        out.shapes
            .iter()
            .filter_map(|c| match &c.shape {
                Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn shows_what_the_event_says() {
        assert_eq!(texts(&json!({})), vec!["WAITING FOR THE FIRST HAND"]);
        let over = texts(
            &json!({"type": "practice_hand", "hand": 7, "board": ["2c", "3d", "4h"],
                                 "results": [{"seat": 1, "name": "P1", "pos": "SB", "result_bb": 3, "hole": ["As", "Ks"]},
                                             {"seat": 2, "name": "P2", "pos": "BB", "result_bb": -3}]}),
        );
        for want in ["HAND OVER · HAND 7", "P1", "P2", "+3 bb", "-3 bb", "A", "K"] {
            assert!(over.iter().any(|t| t == want), "{want:?} not in {over:?}");
        }
        assert!(
            !over.iter().any(|t| t.starts_with("pot")),
            "a finished hand shows no pot"
        );
        // heads-up: the platform's two seats, chips turned into big blinds
        let hu = texts(
            &json!({"type": "decision", "big": 100, "pos": 1, "my_stack": 19800, "their_stack": 19900,
                               "street": 1, "pot": 400, "board": ["7h", "4s", "4h"], "hole": ["Kd", "8h"]}),
        );
        for want in [
            "FLOP",
            "Kestrel",
            "Opponent",
            "BTN · 198 bb",
            "BB · 199 bb",
            "pot 4 bb",
        ] {
            assert!(hu.iter().any(|t| t == want), "{want:?} not in {hu:?}");
        }
    }
}
