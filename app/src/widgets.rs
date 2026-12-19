//! The pieces every page uses, as the Qt app's: a card (a panel with a small upper-case title), the primary
//! (orange) button, and Kestrel's options as probability bars.

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Stroke, Vec2,
};
use serde_json::Value;

use crate::theme::Palette;
use crate::util::{num, string, string_or};

/// a panel with an optional upper-case title, filling the space it is given
pub fn card<R>(
    ui: &mut egui::Ui,
    pal: &Palette,
    title: &str,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    Frame::new()
        .fill(pal.panel)
        .stroke(Stroke::new(1.0, pal.line))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 14,
            bottom: 16,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if !title.is_empty() {
                ui.label(
                    RichText::new(title.to_uppercase())
                        .size(11.0)
                        .strong()
                        .color(pal.muted),
                );
            }
            add(ui)
        })
        .inner
}

/// a card of a fixed outer height
pub fn card_sized<R>(
    ui: &mut egui::Ui,
    pal: &Palette,
    title: &str,
    size: Vec2,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
        ui.set_min_size(size);
        // the frame's margins and border, and the title's line
        let chrome = 32.0 + if title.is_empty() { 0.0 } else { 24.0 };
        card(ui, pal, title, |ui| {
            ui.set_min_height((size.y - chrome).max(0.0));
            add(ui)
        })
    })
    .inner
}

pub fn primary(ui: &mut egui::Ui, pal: &Palette, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(Color32::WHITE).strong())
            .fill(pal.accent)
            .stroke(Stroke::new(1.0, pal.accent)),
    )
}

pub fn muted(pal: &Palette, text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(pal.muted)
}

/// one option: its name, a bar as long as its probability, the percentage
fn bar_row(
    ui: &mut egui::Ui,
    pal: &Palette,
    name: RichText,
    p: f64,
    fill: Color32,
    pct: String,
    name_share: f32,
) {
    let w = ui.available_width();
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(w * name_share, 18.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(w * name_share);
                ui.label(name);
            },
        );
        let bw = (w * (0.86 - name_share)).max(20.0);
        let (r, _) = ui.allocate_exact_size(Vec2::new(bw, 8.0), Sense::hover());
        ui.painter().rect_filled(r, 0, pal.line);
        let share = (p.clamp(0.0, 1.0) as f32).max(0.01);
        ui.painter().rect_filled(
            egui::Rect::from_min_size(r.min, Vec2::new(r.width() * share, r.height())),
            0,
            fill,
        );
        ui.allocate_ui_with_layout(
            Vec2::new(w * 0.1, 18.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.label(RichText::new(pct).monospace());
            },
        );
    });
}

/// a live table's decision (window.cpp showTable): the chosen move in bold and in the accent colour
pub fn decision_bars(ui: &mut egui::Ui, pal: &Palette, e: &Value) {
    for o in crate::util::arr(e, "options") {
        let pr = num(o, "prob", 0.0);
        let label = string_or(o, "label", &string_or(o, "kind", &string(o, "action")));
        let chose = e.get("chose").and_then(Value::as_str);
        let chosen = o["chosen"].as_bool().unwrap_or(false)
            || chose.is_some_and(|c| string(o, "action") == c);
        let name = if chosen {
            RichText::new(label).strong()
        } else {
            RichText::new(label)
        };
        let fill = if chosen { pal.accent } else { pal.accent2 };
        bar_row(
            ui,
            pal,
            name,
            pr,
            fill,
            format!("{}%", (pr * 100.0 + 0.5) as i64),
            0.34,
        );
    }
}

/// advice (study.cpp bars): the model's favourite in bold and the accent colour, and yours marked
pub fn advice_bars(ui: &mut egui::Ui, pal: &Palette, opts: &[Value], chosen: Option<usize>) {
    let best = opts.iter().map(|o| num(o, "prob", 0.0)).fold(0.0, f64::max);
    for (k, o) in opts.iter().enumerate() {
        let pr = num(o, "prob", 0.0);
        let mut label = string_or(o, "label", &string(o, "action"));
        if label.is_empty() {
            label = string(o, "action");
        }
        if o.get("to").is_some() && string(o, "action") == "raise" && o.get("label").is_none() {
            label += &format!(" to {:.0}", num(o, "to", 0.0));
        }
        let top = pr == best;
        let name = if Some(k) == chosen {
            RichText::new(format!("{label}  (you)")).strong()
        } else if top {
            RichText::new(label).strong()
        } else {
            RichText::new(label)
        };
        let pct = if pr < 0.1 && pr > 0.0 {
            format!("{:.1}%", pr * 100.0)
        } else {
            format!("{:.0}%", pr * 100.0)
        };
        bar_row(
            ui,
            pal,
            name,
            pr,
            if top { pal.accent } else { pal.accent2 },
            pct,
            0.36,
        );
    }
}
