//! Results: every recorded session totalled by kind, connector and model (GET /v1/results, as the web app's Results
//! view), with the cumulative result of the row picked.

use eframe::egui::{self, pos2, RichText, Sense, Stroke, Vec2};
use egui_extras::{Column, TableBuilder};
use serde_json::Value;

use crate::client::{Client, Reply, Tag};
use crate::theme::Palette;
use crate::util::{arr, int, num, sign, string};
use crate::widgets::{card, card_sized, muted};

const KINDS: [(&str, &str); 3] = [
    ("", "All"),
    ("session", "Platforms"),
    ("practice", "Practice"),
];

pub struct ResultsPage {
    kind: &'static str,
    groups: Vec<Value>,
    /// the picked row's kind|connector|model|solver, not its index: rows re-sort by recency on every reload
    pick: String,
    error: String,
    loaded: bool,
}

fn key(g: &Value) -> String {
    format!(
        "{}|{}|{}|{}",
        string(g, "kind"),
        string(g, "connector"),
        string(g, "model"),
        string(g, "solver")
    )
}

/// the model, and the solver when it is not the blueprint alone: the river re-solve's hands are their own row
fn name(g: &Value) -> String {
    let s = string(g, "solver");
    if s.is_empty() || s == "none" {
        dash(string(g, "model"))
    } else {
        format!("{} + {s}", dash(string(g, "model")))
    }
}

fn dash(s: String) -> String {
    if s.is_empty() {
        "—".into()
    } else {
        s
    }
}

/// "+1.5 [-0.2, +3.1]", or "—" when there is no estimate
fn rate(v: &Value, ci: &Value) -> String {
    match (v.as_f64(), ci[0].as_f64(), ci[1].as_f64()) {
        (Some(m), Some(lo), Some(hi)) => format!("{} [{}, {}]", sign(m), sign(lo), sign(hi)),
        (Some(m), ..) => sign(m),
        _ => "—".into(),
    }
}

/// the cumulative big blinds by hand, with the zero line
fn chart(ui: &mut egui::Ui, pal: &Palette, g: &Value) {
    let pts: Vec<(f64, f64)> = arr(g, "series")
        .iter()
        .filter_map(|p| Some((p[0].as_f64()?, p[1].as_f64()?)))
        .collect();
    if pts.len() < 2 {
        ui.label(muted(pal, "No hands with a result yet."));
        return;
    }
    let size = Vec2::new(
        ui.available_width(),
        (ui.available_height() - 22.0).max(80.0),
    );
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let n = pts.last().map_or(1.0, |p| p.0).max(1.0);
    let lo = pts.iter().fold(0.0f64, |a, p| a.min(p.1));
    let hi = pts.iter().fold(0.0f64, |a, p| a.max(p.1));
    let span = (hi - lo).max(1e-9);
    let at = |x: f64, y: f64| {
        pos2(
            rect.left() + (x / n) as f32 * rect.width(),
            rect.bottom() - 8.0 - ((y - lo) / span) as f32 * (rect.height() - 16.0),
        )
    };
    let paint = ui.painter_at(rect);
    let zero = at(0.0, 0.0).y;
    paint.line_segment(
        [pos2(rect.left(), zero), pos2(rect.right(), zero)],
        Stroke::new(1.0, pal.line),
    );
    let up = pts.last().is_some_and(|p| p.1 >= 0.0);
    let line: Vec<_> = pts.iter().map(|p| at(p.0, p.1)).collect();
    paint.add(egui::Shape::line(
        line,
        Stroke::new(2.0, if up { pal.win } else { pal.loss }),
    ));
    ui.horizontal(|ui| {
        ui.label(muted(pal, "0"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(muted(
                pal,
                format!("{n:.0} hands · {hi:.0} bb high · {lo:.0} bb low"),
            ));
        });
    });
}

impl ResultsPage {
    pub fn new() -> ResultsPage {
        ResultsPage {
            kind: "",
            groups: vec![],
            pick: String::new(),
            error: String::new(),
            loaded: false,
        }
    }

    pub fn reload(&self, c: &Client) {
        c.get(
            format!("/v1/results?kind={}&points=400", self.kind),
            Tag::Results(self.kind.to_string()),
        );
    }

    pub fn on_reply(&mut self, r: &Reply) {
        // an answer for a filter since changed is dropped
        if r.tag != Tag::Results(self.kind.to_string()) {
            return;
        }
        self.loaded = true;
        if r.status != 200 {
            let e = string(&r.body, "error");
            self.error = [r.err.clone(), e, format!("HTTP {}", r.status)]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            return;
        }
        self.error.clear();
        self.groups = arr(&r.body, "results").clone();
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, c: &Client, pal: &Palette) {
        ui.horizontal(|ui| {
            for (k, name) in KINDS {
                if ui.selectable_label(self.kind == k, name).clicked() && self.kind != k {
                    self.kind = k;
                    self.pick.clear();
                    self.groups.clear();
                    self.loaded = false;
                    self.reload(c);
                }
            }
            ui.label(muted(
                pal,
                "Every recorded session, totalled by model and connector.",
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Reload").clicked() {
                    self.reload(c);
                }
            });
        });
        ui.add_space(8.0);
        if !self.error.is_empty() {
            ui.colored_label(pal.loss, &self.error);
            return;
        }
        if !self.loaded {
            ui.label(muted(pal, "Loading…"));
            return;
        }
        if self.groups.is_empty() {
            ui.label(muted(
                pal,
                "No hands with a result in big blinds yet. Practice tournaments are scored by finishing place, \
                 so they are not counted here.",
            ));
            return;
        }
        let w = ui.available_width();
        let at = self
            .groups
            .iter()
            .position(|g| key(g) == self.pick)
            .unwrap_or(0);
        let g = &self.groups[at];
        let title = format!(
            "{} · {} · cumulative big blinds",
            name(g),
            string(g, "connector")
        );
        card_sized(ui, pal, &title, Vec2::new(w, 260.0), |ui| chart(ui, pal, g));
        ui.add_space(12.0);
        let mut pick = None;
        card(ui, pal, "Every model and connector", |ui| {
            // an interval wrapped over three lines breaks the rows apart; the columns widen to fit instead
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            TableBuilder::new(ui)
                .id_salt("results_table")
                .striped(true)
                .sense(Sense::click())
                .column(Column::remainder().at_least(220.0))
                .columns(Column::auto().at_least(70.0), 6)
                .header(22.0, |mut row| {
                    for h in [
                        "Model · connector",
                        "Sessions",
                        "Hands",
                        "Won (bb)",
                        "bb/100 [95%]",
                        "Luck-adjusted bb/100 [95%]",
                        "Last",
                    ] {
                        row.col(|ui| {
                            ui.label(RichText::new(h).strong().color(pal.muted));
                        });
                    }
                })
                .body(|body| {
                    body.rows(22.0, self.groups.len(), |mut row| {
                        let i = row.index();
                        let r = &self.groups[i];
                        row.set_selected(i == at);
                        let practice = if string(r, "kind") == "practice" {
                            " (practice)"
                        } else {
                            ""
                        };
                        let name = format!("{} · {}{practice}", name(r), string(r, "connector"));
                        let won = num(r, "won_bb", 0.0);
                        let last: String = string(r, "last").chars().take(10).collect();
                        row.col(|ui| {
                            ui.label(name);
                        });
                        row.col(|ui| {
                            ui.monospace(int(r, "sessions", 0).to_string());
                        });
                        row.col(|ui| {
                            ui.monospace(int(r, "hands", 0).to_string());
                        });
                        row.col(|ui| {
                            ui.label(RichText::new(sign(won)).monospace().color(if won >= 0.0 {
                                pal.win
                            } else {
                                pal.loss
                            }));
                        });
                        row.col(|ui| {
                            ui.monospace(rate(&r["bb100"], &r["ci95"]));
                        });
                        row.col(|ui| {
                            let l = &r["luck"];
                            ui.monospace(rate(&l["adjusted_bb100"], &l["adjusted_ci95"]));
                        });
                        row.col(|ui| {
                            ui.label(muted(pal, last));
                        });
                        if row.response().clicked() {
                            pick = Some(i);
                        }
                    });
                });
            ui.add_space(6.0);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.label(muted(
                pal,
                "The luck-adjusted rate takes the luck of the cards out (on heads-up connectors, over every hand whose \
                 cards were shown) and is the one to judge a model by. Practice tournaments are scored by \
                 place, so they are left out. A model played with the river re-solve (+ kestrel-river) is its \
                 own row. A session on the default heads-up model is stored under its pack \
                 (hu-blueprint-run10); the hu-blueprint row holds older sessions, from whichever pack was the \
                 default then.",
            ));
        });
        if let Some(i) = pick {
            self.pick = key(&self.groups[i]);
        }
    }
}
