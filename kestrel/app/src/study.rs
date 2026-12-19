//! The study screens: Review (finished hands from the session logs), Spot study (Kestrel's advice for any spot you
//! describe), Trainer (pre-flop tournament spots: your move against the model's) and Opponents (the players met).

use eframe::egui::{self, RichText, Vec2};
use egui_extras::{Column, TableBuilder};
use serde_json::{json, Map, Value};

use kestrel::core::random::Mt64;

use crate::client::{sessions_dir, Client, Reply, Run, Tag};
use crate::table_view::table_view;
use crate::theme::Palette;
use crate::util::{arr, boolean, int, num, sign, string, string_or};
use crate::widgets::{advice_bars, card, card_sized, muted, primary};

/// "Ah Kd" or "AhKd" or "Ah,Kd": the two-character cards
fn cards_of(text: &str) -> Vec<Value> {
    let t: Vec<char> = text.chars().filter(|c| *c != ' ' && *c != ',').collect();
    t.chunks(2)
        .filter(|c| c.len() == 2)
        .map(|c| Value::String(c.iter().collect()))
        .collect()
}

fn joined(v: &Value, k: &str) -> String {
    arr(v, k)
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ")
}

/// a file's modification time as yyyy-MM-dd HH:mm, local time
fn stamp(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            sec: i32,
            min: i32,
            hour: i32,
            mday: i32,
            mon: i32,
            year: i32,
            wday: i32,
            yday: i32,
            isdst: i32,
            gmtoff: std::ffi::c_long,
            zone: *const std::ffi::c_char,
        }
        extern "C" {
            fn localtime_r(t: *const i64, tm: *mut Tm) -> *mut Tm;
        }
        let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
        // SAFETY: localtime_r fills the struct it is given and keeps no pointer to it
        if !unsafe { localtime_r(&secs, tm.as_mut_ptr()) }.is_null() {
            let tm = unsafe { tm.assume_init() };
            return format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                tm.year + 1900,
                tm.mon + 1,
                tm.mday,
                tm.hour,
                tm.min
            );
        }
    }
    // UTC (civil from days)
    let (d, s) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = d + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        s / 3600,
        s / 60 % 60
    )
}

// ---- prize equity under both models (Malmuth-Harville, Malmuth-Weitzman) ----

#[derive(Default)]
pub struct Equity {
    players: Vec<(String, f64)>,
    me: String,
    mh: Option<Vec<f64>>,
    mw: Option<Vec<f64>>,
}

impl Equity {
    fn ask(
        c: &Client,
        players: &[Value],
        payouts: &[Value],
        me: &str,
        trainer: bool,
        seq: u64,
    ) -> Equity {
        let stacks: Vec<f64> = players.iter().map(|p| num(p, "stack", 0.0)).collect();
        for model in ["mh", "mw"] {
            c.post(
                "/v1/icm",
                json!({"stacks": stacks, "payouts": payouts, "model": model}),
                Tag::Icm {
                    trainer,
                    seq,
                    model,
                },
            );
        }
        Equity {
            players: players
                .iter()
                .map(|p| (string(p, "id"), num(p, "stack", 0.0)))
                .collect(),
            me: me.into(),
            mh: None,
            mw: None,
        }
    }

    fn take(&mut self, model: &str, r: &Reply) {
        if !r.err.is_empty() {
            return;
        }
        let e: Vec<f64> = arr(&r.body, "equity")
            .iter()
            .map(|x| x.as_f64().unwrap_or(0.0))
            .collect();
        if model == "mh" {
            self.mh = Some(e);
        } else {
            self.mw = Some(e);
        }
    }

    fn ready(&self) -> bool {
        self.mh.is_some() && self.mw.is_some()
    }

    fn show(&self, ui: &mut egui::Ui, pal: &Palette, id: &str) {
        let (Some(mh), Some(mw)) = (&self.mh, &self.mw) else {
            return;
        };
        ui.add_space(6.0);
        ui.label(RichText::new("Prize equity at the start of the hand").strong());
        egui::Grid::new(id).spacing([16.0, 4.0]).show(ui, |ui| {
            for h in [
                "player",
                "chips",
                "ICM (Malmuth-Harville)",
                "Malmuth-Weitzman",
            ] {
                ui.label(muted(pal, h));
            }
            ui.end_row();
            for (k, (name, stack)) in self.players.iter().enumerate() {
                if *name == self.me {
                    ui.label(RichText::new(format!("{name} (you)")).strong());
                } else {
                    ui.label(name);
                }
                ui.label(format!("{stack:.0}"));
                ui.label(format!("{:.1}%", mh.get(k).copied().unwrap_or(0.0) * 100.0));
                ui.label(format!("{:.1}%", mw.get(k).copied().unwrap_or(0.0) * 100.0));
                ui.end_row();
            }
        });
    }
}

// ---- Review: the hands of finished and running sessions, from their logs ----

pub struct ReviewPage {
    dir: String,
    sessions: Vec<(String, String)>, // (label, path)
    session: Option<usize>,
    lines: Vec<Value>,
    rows: Vec<String>,
    hand: Option<usize>,
    summary: String,
    luck: Option<String>,
}

impl ReviewPage {
    pub fn new() -> ReviewPage {
        let mut p = ReviewPage {
            dir: sessions_dir(),
            sessions: vec![],
            session: None,
            lines: vec![],
            rows: vec![],
            hand: None,
            summary: String::new(),
            luck: None,
        };
        p.reload();
        p
    }

    pub fn reload(&mut self) {
        let mut found: Vec<(std::time::SystemTime, String, String)> = vec![];
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let path = e.path();
                if !path.is_dir() || !path.join("hands.jsonl").exists() {
                    continue;
                }
                let t = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                let name = e.file_name().to_string_lossy().into_owned();
                found.push((
                    t,
                    format!("{name}\n{}", stamp(t)),
                    path.to_string_lossy().into_owned(),
                ));
            }
        }
        found.sort_by_key(|f| std::cmp::Reverse(f.0)); // newest first
        self.sessions = found.into_iter().map(|(_, l, p)| (l, p)).collect();
        self.session = None;
        self.lines.clear();
        self.rows.clear();
        self.hand = None;
        if self.sessions.is_empty() {
            self.summary = format!("No session logs in {} yet.", self.dir);
        } else {
            self.open(0);
        }
    }

    fn open(&mut self, k: usize) {
        self.session = Some(k);
        self.lines.clear();
        self.rows.clear();
        self.hand = None;
        self.luck = None;
        let Ok(text) = std::fs::read_to_string(format!("{}/hands.jsonl", self.sessions[k].1))
        else {
            return;
        };
        let (mut total, mut sq, mut n, mut practice) = (0.0, 0.0, 0usize, 0usize);
        for line in text.lines() {
            let Ok(h @ Value::Object(_)) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if h.as_object().is_some_and(Map::is_empty) {
                continue;
            }
            let (mut hole, label, mut r);
            let mut scored = h.get("result_bb").is_some();
            r = 0.0;
            if h.get("results").is_some() {
                // a practice hand: your seat's result, or none
                practice += 1;
                hole = String::new();
                if let Some(mine) = arr(&h, "results")
                    .iter()
                    .rev()
                    .find(|v| boolean(v, "you", false))
                {
                    r = num(mine, "result_bb", 0.0);
                    scored = true;
                    hole = arr(mine, "hole").iter().filter_map(Value::as_str).collect();
                }
                label = format!("{} actions", arr(&h, "log").len());
            } else {
                r = num(&h, "result_bb", 0.0);
                hole = joined(&h, "hole");
                label = string(&h, "action");
            }
            if scored {
                total += r;
                sq += r * r;
                n += 1;
            }
            let short: String = label.chars().take(40).collect();
            self.lines.push(h);
            self.rows.push(format!(
                "#{}  {}  {}{}",
                self.lines.len(),
                hole.trim(),
                short,
                if scored {
                    format!("   {} bb", sign(r))
                } else {
                    String::new()
                }
            ));
        }
        self.summary = if n > 0 {
            let m = total / n as f64;
            let sd = (sq / n as f64 - m * m).max(0.0).sqrt();
            let half = 1.96 * sd / (n as f64).sqrt();
            format!(
                "{n} hands · {} bb · {} bb/100 [{}, {}]",
                sign(total),
                sign(m * 100.0),
                sign((m - half) * 100.0),
                sign((m + half) * 100.0)
            )
        } else {
            format!(
                "{} hands{}",
                self.lines.len(),
                if practice > 0 {
                    " (practice, Kestrel in every seat)"
                } else {
                    ""
                }
            )
        };
        if !self.lines.is_empty() {
            self.hand = Some(self.lines.len() - 1);
        }
    }

    pub fn on_luck(&mut self, out: String) {
        self.luck = Some(out);
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, c: &Client, pal: &Palette, dark: bool) {
        ui.horizontal(|ui| {
            ui.label(format!("Sessions in {}", self.dir));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Reload").clicked() {
                    self.reload();
                }
                if ui.button("Other folder…").clicked() {
                    if let Some(d) = rfd::FileDialog::new()
                        .set_title("Sessions folder")
                        .set_directory(&self.dir)
                        .pick_folder()
                    {
                        self.dir = d.to_string_lossy().into_owned();
                        self.reload();
                    }
                }
                let luck = ui.button("Luck-adjusted result").on_hover_text(
                    "AIVAT-style: removes the luck of the cards from a heads-up session's result",
                );
                if luck.clicked() {
                    if let Some(k) = self.session {
                        c.run_kestreld(vec!["luck".into(), self.sessions[k].1.clone()], Run::Luck);
                    }
                }
            });
        });
        egui::Panel::left("review_sessions")
            .resizable(true)
            .default_size(260.0)
            .show_separator_line(false)
            .show(ui, |ui| {
                let h = ui.available_height();
                card_sized(
                    ui,
                    pal,
                    "Sessions",
                    Vec2::new(ui.available_width(), h),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("review_s")
                            .show(ui, |ui| {
                                let mut pick = None;
                                for (k, (label, _)) in self.sessions.iter().enumerate() {
                                    if ui
                                        .selectable_label(self.session == Some(k), label)
                                        .clicked()
                                    {
                                        pick = Some(k);
                                    }
                                }
                                if let Some(k) = pick {
                                    self.open(k);
                                }
                            });
                    },
                );
            });
        egui::Panel::left("review_hands")
            .resizable(true)
            .default_size(360.0)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.label(&self.summary);
                let h = ui.available_height();
                card_sized(ui, pal, "Hands", Vec2::new(ui.available_width(), h), |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("review_h")
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for (k, row) in self.rows.iter().enumerate() {
                                if ui
                                    .selectable_label(
                                        self.hand == Some(k),
                                        RichText::new(row).monospace(),
                                    )
                                    .clicked()
                                {
                                    self.hand = Some(k);
                                    self.luck = None;
                                }
                            }
                        });
                });
            });
        let h = ui.available_height();
        let w = ui.available_width();
        let mut shown = self
            .hand
            .and_then(|k| self.lines.get(k))
            .cloned()
            .unwrap_or(Value::Null);
        let practice = shown.get("results").is_some();
        if let Some(o) = shown.as_object_mut() {
            if practice {
                // drawn as the table showed it at the end
                let five = o
                    .get("board")
                    .and_then(Value::as_array)
                    .is_some_and(|b| b.len() == 5);
                o.insert("type".into(), json!("practice_hand"));
                o.insert("showdown".into(), json!(five));
            } else {
                o.insert("type".into(), json!("hand"));
            }
        }
        card(ui, pal, "", |ui| {
            table_view(
                ui,
                &shown,
                dark,
                false,
                Vec2::new(ui.available_width(), (h * 0.6 - 40.0).max(260.0)),
            );
        });
        card_sized(
            ui,
            pal,
            "This hand",
            Vec2::new(w, ui.available_height()),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("review_d")
                    .show(ui, |ui| {
                        if let Some(out) = &self.luck {
                            ui.label(RichText::new(out).monospace());
                            return;
                        }
                        if shown.is_null() {
                            return;
                        }
                        if practice {
                            hand_log(ui, &shown);
                        } else {
                            ui.label(RichText::new(string(&shown, "action")).monospace());
                            for d in arr(&shown, "decisions") {
                                ui.label(format!(
                                    "street {}: {}",
                                    int(d, "street", 0),
                                    string(d, "chose")
                                ));
                            }
                            let r = num(&shown, "result_bb", 0.0);
                            ui.horizontal(|ui| {
                                ui.label("result");
                                ui.label(
                                    RichText::new(format!("{} bb", sign(r)))
                                        .strong()
                                        .color(if r >= 0.0 { pal.win } else { pal.loss }),
                                );
                            });
                            if shown.get("model").is_some() {
                                ui.label(muted(
                                    pal,
                                    format!(
                                        "{} + {}",
                                        string(&shown, "model"),
                                        string_or(&shown, "solver", "none")
                                    ),
                                ));
                            }
                        }
                    });
            },
        );
    }
}

/// a hand's actions, one a line: street · position name action
pub fn hand_log(ui: &mut egui::Ui, e: &Value) {
    const STREETS: [&str; 4] = ["Pre-flop", "Flop", "Turn", "River"];
    for x in arr(e, "log") {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(format!(
                "{} · {} {}",
                STREETS[int(x, "street", 0).clamp(0, 3) as usize],
                string(x, "pos"),
                string(x, "name")
            ));
            ui.label(RichText::new(string(x, "action")).strong());
        });
    }
}

// ---- Spot study: describe a spot, see Kestrel's advice ----

pub struct SpotPage {
    pub models: Vec<String>,
    game: usize,
    model: String,
    solver: String,
    stacks: String,
    button: i64,
    me: i64,
    sb: i64,
    bb: i64,
    ante: i64,
    hole: String,
    board: String,
    actions: String,
    payouts: String,
    hu_action: String,
    hu_pos: usize,
    hu_hole: String,
    hu_board: String,
    seq: u64,
    asking: bool,
    answer: Option<Result<Value, String>>,
    view: Value,
    equity: Equity,
}

impl SpotPage {
    pub fn new() -> SpotPage {
        SpotPage {
            models: vec![],
            game: 0,
            model: String::new(),
            solver: "none".into(),
            stacks: "1500, 900, 2200, 1800, 1200, 2600".into(),
            button: 1,
            me: 2,
            sb: 25,
            bb: 50,
            ante: 50,
            hole: "Ah Kd".into(),
            board: String::new(),
            actions: "P4 0 raise 125\nP5 0 fold\nP6 0 fold\nP1 0 fold".into(),
            payouts: "0.5, 0.3, 0.2".into(),
            hu_action: "b200c/".into(),
            hu_pos: 0,
            hu_hole: "Ah Kd".into(),
            hu_board: "7d Ts 2c".into(),
            seq: 0,
            asking: false,
            answer: None,
            view: Value::Null,
            equity: Equity::default(),
        }
    }

    pub fn set_models(&mut self, nine: Vec<String>) {
        if !nine.contains(&self.model) {
            self.model = nine.first().cloned().unwrap_or_default();
        }
        self.models = nine;
    }

    fn ask(&mut self, c: &Client) {
        let body = if self.game == 1 {
            json!({"game": "headsup", "action": self.hu_action.trim(), "pos": self.hu_pos,
                   "hole": cards_of(&self.hu_hole), "board": cards_of(&self.hu_board), "solver": self.solver})
        } else {
            let players: Vec<Value> = self
                .stacks
                .split(',')
                .filter(|s| !s.is_empty())
                .enumerate()
                .map(|(k, s)| json!({"id": format!("P{}", k + 1), "stack": s.trim().parse::<f64>().unwrap_or(0.0)}))
                .collect();
            let mut acts = vec![];
            for line in self.actions.lines() {
                let w: Vec<&str> = line.split_whitespace().collect();
                if w.len() < 3 {
                    continue;
                }
                let mut a = json!({"player": w[0], "street": w[1].parse::<i64>().unwrap_or(0), "kind": w[2]});
                if w.len() > 3 {
                    a["to"] = json!(w[3].parse::<f64>().unwrap_or(0.0));
                }
                acts.push(a);
            }
            let pay: Vec<f64> = self
                .payouts
                .split(',')
                .filter(|s| !s.is_empty())
                .map(|x| x.trim().parse::<f64>().unwrap_or(0.0))
                .collect();
            json!({"game": "ninemax", "model": self.model, "players": players,
                   "button": format!("P{}", self.button), "me": format!("P{}", self.me),
                   "sb": self.sb, "bb": self.bb, "ante": self.ante,
                   "hole": cards_of(&self.hole), "board": cards_of(&self.board),
                   "actions": acts, "payouts": pay, "similar": 8})
        };
        self.seq += 1;
        self.asking = true;
        self.answer = None;
        self.equity = Equity::default();
        if body["game"] == "ninemax" && !arr(&body, "payouts").is_empty() {
            self.equity = Equity::ask(
                c,
                arr(&body, "players"),
                arr(&body, "payouts"),
                &string(&body, "me"),
                false,
                self.seq,
            );
        }
        c.post("/v1/decide", body, Tag::SpotDecide(self.seq));
    }

    pub fn on_reply(&mut self, r: &Reply) {
        match &r.tag {
            Tag::SpotDecide(s) if *s == self.seq => {
                self.asking = false;
                let e = r
                    .body
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|e| !e.is_empty());
                if !r.err.is_empty() || e.is_some() {
                    self.answer = Some(Err(if r.err.is_empty() {
                        e.unwrap_or("").to_string()
                    } else {
                        r.err.clone()
                    }));
                    return;
                }
                self.view = r.body.get("view").cloned().unwrap_or(Value::Null);
                self.answer = Some(Ok(r.body.clone()));
            }
            Tag::Icm {
                trainer: false,
                seq,
                model,
            } if *seq == self.seq => self.equity.take(model, r),
            _ => {}
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, c: &Client, pal: &Palette, dark: bool) {
        egui::Panel::left("spot_form")
            .resizable(true)
            .default_size(480.0)
            .show_separator_line(false)
            .show(ui, |ui| {
                let h = ui.available_height();
                card_sized(
                    ui,
                    pal,
                    "The spot",
                    Vec2::new(ui.available_width(), h),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("spot_f")
                            .show(ui, |ui| self.form(ui, c, pal));
                    },
                );
            });
        let h = ui.available_height();
        card(ui, pal, "", |ui| {
            table_view(
                ui,
                &self.view,
                dark,
                false,
                Vec2::new(ui.available_width(), (h * 0.6 - 40.0).max(260.0)),
            );
        });
        card_sized(
            ui,
            pal,
            "Kestrel's advice",
            Vec2::new(ui.available_width(), ui.available_height()),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("spot_a")
                    .show(ui, |ui| self.answer_ui(ui, pal));
            },
        );
    }

    fn form(&mut self, ui: &mut egui::Ui, c: &Client, pal: &Palette) {
        egui::Grid::new("spot_head")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Game");
                const GAMES: [&str; 2] = ["2-9 handed table (9-max model)", "Heads-up (blueprint)"];
                egui::ComboBox::from_id_salt("spot_game")
                    .selected_text(GAMES[self.game])
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (k, g) in GAMES.iter().enumerate() {
                            ui.selectable_value(&mut self.game, k, *g);
                        }
                    });
                ui.end_row();
                ui.label("Model");
                egui::ComboBox::from_id_salt("spot_model")
                    .selected_text(self.model.clone())
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for m in &self.models {
                            ui.selectable_value(&mut self.model, m.clone(), m);
                        }
                    });
                ui.end_row();
            });
        ui.separator();
        let wide = ui.available_width() - 160.0;
        if self.game == 1 {
            egui::Grid::new("spot_hu").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("Action string");
                ui.add(egui::TextEdit::singleline(&mut self.hu_action).desired_width(wide)).on_hover_text(
                    "ACPC action string: k check, c call, f fold, b<street total> bet or raise, streets split by /",
                );
                ui.end_row();
                ui.label("Position");
                const POS: [&str; 2] = ["0: big blind", "1: small blind (button)"];
                egui::ComboBox::from_id_salt("spot_pos").selected_text(POS[self.hu_pos]).show_ui(ui, |ui| {
                    for (k, p) in POS.iter().enumerate() {
                        ui.selectable_value(&mut self.hu_pos, k, *p);
                    }
                });
                ui.end_row();
                ui.label("Your cards");
                ui.add(egui::TextEdit::singleline(&mut self.hu_hole).desired_width(wide));
                ui.end_row();
                ui.label("Board");
                ui.add(egui::TextEdit::singleline(&mut self.hu_board).desired_width(wide));
                ui.end_row();
                ui.label("Solver");
                egui::ComboBox::from_id_salt("spot_solver").selected_text(self.solver.clone()).show_ui(ui, |ui| {
                    for s in ["none", "kestrel-river", "texassolver"] {
                        ui.selectable_value(&mut self.solver, s.to_string(), s);
                    }
                });
                ui.end_row();
            });
        } else {
            egui::Grid::new("spot_table").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("Stacks (chips)");
                ui.add(egui::TextEdit::singleline(&mut self.stacks).desired_width(wide))
                    .on_hover_text("Chips at the start of the hand, in seat order (clockwise); players are P1, P2, ...");
                ui.end_row();
                ui.label("Button (seat)");
                ui.add(egui::DragValue::new(&mut self.button).range(1..=9));
                ui.end_row();
                ui.label("You (seat)");
                ui.add(egui::DragValue::new(&mut self.me).range(1..=9));
                ui.end_row();
                ui.label("Small / big blind");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut self.sb).range(1..=1_000_000));
                    ui.add(egui::DragValue::new(&mut self.bb).range(1..=1_000_000));
                    ui.label("big-blind ante");
                    ui.add(egui::DragValue::new(&mut self.ante).range(0..=1_000_000));
                });
                ui.end_row();
                ui.label("Your cards");
                ui.add(egui::TextEdit::singleline(&mut self.hole).desired_width(wide));
                ui.end_row();
                ui.label("Board");
                ui.add(egui::TextEdit::singleline(&mut self.board).hint_text("e.g. 7d Ts 2c").desired_width(wide));
                ui.end_row();
                ui.label("Actions so far");
                ui.add(egui::TextEdit::multiline(&mut self.actions).desired_rows(4).desired_width(wide).code_editor())
                    .on_hover_text(
                        "One action a line: player street(0-3) kind [to], kinds fold check call bet raise allin; \
                         'to' is the street total after the action",
                    );
                ui.end_row();
                ui.label("Payouts");
                ui.add(egui::TextEdit::singleline(&mut self.payouts).desired_width(wide))
                    .on_hover_text("Prize shares of the places still to be paid, first place first; empty: chips");
                ui.end_row();
            });
        }
        ui.add_space(8.0);
        if primary(ui, pal, "Ask Kestrel").clicked() {
            self.ask(c);
        }
    }

    fn answer_ui(&self, ui: &mut egui::Ui, pal: &Palette) {
        if self.asking {
            ui.label(muted(pal, "Asking…"));
            return;
        }
        let r = match &self.answer {
            None => return,
            Some(Err(e)) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Kestrel could not read this spot:");
                    ui.label(RichText::new(e).strong());
                });
                return;
            }
            Some(Ok(r)) => r,
        };
        advice_bars(ui, pal, arr(r, "options"), None);
        if r.get("value_bb").is_some() {
            ui.label(muted(
                pal,
                format!(
                    "value {} bb · {}",
                    sign(num(r, "value_bb", 0.0)),
                    string(r, "model")
                ),
            ));
        }
        if r.get("on_tree").is_some() {
            ui.label(muted(
                pal,
                format!(
                    "{}{}",
                    if boolean(r, "on_tree", false) {
                        "on the blueprint's tree"
                    } else {
                        "off the tree"
                    },
                    if boolean(r, "resolved", false) {
                        " · re-solved"
                    } else {
                        ""
                    }
                ),
            ));
        }
        if int(r, "translated", 0) != 0 {
            ui.label(muted(
                pal,
                format!(
                    "{} bet(s) at sizes the model does not use",
                    int(r, "translated", 0)
                ),
            ));
        }
        // the stored spots the network sees as most like this one (cosine similarity of its embeddings, kestrel.db)
        let sim = arr(r, "similar");
        if !sim.is_empty() {
            ui.add_space(6.0);
            ui.label(RichText::new("Similar spots Kestrel has played").strong());
            egui::Grid::new("spot_similar")
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    for h in ["cosine", "pos", "cards", "board", "played", "result"] {
                        ui.label(RichText::new(h).strong());
                    }
                    ui.end_row();
                    for o in sim {
                        let hd = o.get("hand").cloned().unwrap_or(Value::Null);
                        ui.label(format!("{:.3}", num(o, "similarity", 0.0)));
                        ui.label(string(o, "pos"));
                        ui.label(RichText::new(joined(&hd, "hole")).monospace());
                        ui.label(RichText::new(joined(&hd, "board")).monospace());
                        ui.label(string(o, "chose"));
                        ui.label(match o.get("result_bb").and_then(Value::as_f64) {
                            Some(x) => format!("{} bb", sign(x)),
                            None => "–".into(),
                        });
                        ui.end_row();
                    }
                });
        }
        if self.equity.ready() {
            self.equity.show(ui, pal, "spot_equity");
            ui.label(muted(
                pal,
                "The model reads Malmuth-Harville; Malmuth-Weitzman is shown for comparison \
                 (research/docs/2026-11-15-tournament-equity-models.md).",
            ));
        }
    }
}

// ---- Trainer: pre-flop tournament spots, your move against the model's ----

pub struct TrainerPage {
    pub models: Vec<String>,
    model: String,
    rng: Mt64,
    seq: u64,
    prompt: String,
    view: Value,
    advice: Value,
    equity: Equity,
    verdict: Option<usize>,
    asked: u32,
    agreed: u32,
    prob_sum: f64,
    open: bool,
    dealing: bool,
}

impl TrainerPage {
    pub fn new() -> TrainerPage {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(5489, |d| d.as_nanos() as u64);
        TrainerPage {
            models: vec![],
            model: String::new(),
            rng: Mt64::new(seed),
            seq: 0,
            prompt: String::new(),
            view: Value::Null,
            advice: Value::Null,
            equity: Equity::default(),
            verdict: None,
            asked: 0,
            agreed: 0,
            prob_sum: 0.0,
            open: false,
            dealing: false,
        }
    }

    pub fn set_models(&mut self, nine: Vec<String>, c: &Client) {
        if !nine.contains(&self.model) {
            self.model = nine.first().cloned().unwrap_or_default();
        }
        self.models = nine;
        if self.asked == 0 && !self.open && !self.dealing && !self.models.is_empty() {
            self.deal(c); // the first spot, as soon as there is a model
        }
    }

    fn int_in(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.rng.uniform_int((hi - lo) as u64) as i64
    }

    /// a random spot: everyone folds to you (first in), or one player opens and you answer
    fn deal(&mut self, c: &Client) {
        const PRIZES: [f64; 9] = [0.30, 0.20, 0.145, 0.105, 0.08, 0.065, 0.05, 0.035, 0.02];
        let n = self.int_in(6, 9) as usize;
        let b = self.int_in(0, n as i64 - 1) as usize;
        let mut players = vec![];
        let mut sum = 0.0;
        for (k, prize) in PRIZES.iter().enumerate().take(n) {
            let bbs = 8.0 * (30.0f64 / 8.0).powf(self.rng.canonical());
            players.push(json!({"id": format!("P{}", k + 1), "stack": (bbs * 100.0).round()}));
            sum += prize;
        }
        let pay: Vec<Value> = PRIZES[..n].iter().map(|p| json!(p / sum)).collect();
        // pre-flop order: under the gun first, the big blind last
        let order: Vec<usize> = (0..n).map(|k| (b + 3 + k) % n).collect();
        let mut cards: Vec<usize> = (0..52).collect();
        for i in (1..52).rev() {
            let j = self.rng.uniform_int(i as u64) as usize;
            cards.swap(i, j);
        }
        let name = |c: usize| {
            format!(
                "{}{}",
                &"23456789TJQKA"[c / 4..c / 4 + 1],
                &"shdc"[c % 4..c % 4 + 1]
            )
        };
        let mut acts = vec![];
        let hero = if self.rng.canonical() < 0.6 {
            let k = self.int_in(0, n as i64 - 2) as usize; // not the big blind: it would win the blinds
            for &o in &order[..k] {
                acts.push(json!({"player": format!("P{}", o + 1), "street": 0, "kind": "fold"}));
            }
            order[k]
        } else {
            let j = self.int_in(0, n as i64 - 2) as usize;
            let k = self.int_in(j as i64 + 1, n as i64 - 1) as usize;
            for (t, &o) in order[..k].iter().enumerate() {
                let mut a = json!({"player": format!("P{}", o + 1), "street": 0});
                if t == j {
                    a["kind"] = json!("raise");
                    a["to"] = json!(if self.int_in(0, 1) == 1 { 200 } else { 250 });
                } else {
                    a["kind"] = json!("fold");
                }
                acts.push(a);
            }
            order[k]
        };
        let me = format!("P{}", hero + 1);
        let body = json!({"game": "ninemax", "model": self.model, "players": players,
                          "button": format!("P{}", b + 1), "me": me, "sb": 50, "bb": 100, "ante": 100,
                          "hole": [name(cards[0]), name(cards[1])], "actions": acts, "payouts": pay});
        self.seq += 1;
        self.open = false;
        self.dealing = true;
        self.verdict = None;
        self.equity = Equity::ask(c, &players, &pay, &me, true, self.seq);
        c.post("/v1/decide", body, Tag::TrainerDecide(self.seq));
    }

    pub fn on_reply(&mut self, r: &Reply) {
        match &r.tag {
            Tag::TrainerDecide(s) if *s == self.seq => {
                self.dealing = false;
                self.advice = r.body.clone();
                if !r.err.is_empty() || arr(&self.advice, "options").is_empty() {
                    let why = if r.err.is_empty() {
                        string(&self.advice, "error")
                    } else {
                        r.err.clone()
                    };
                    self.prompt = format!("Could not deal a spot: {why}");
                    return;
                }
                self.view = self.advice.get("view").cloned().unwrap_or(Value::Null);
                let mut stack = 0.0;
                for s in arr(&self.view, "seats") {
                    if boolean(s, "you", false) {
                        stack = num(s, "stack_bb", 0.0) + num(s, "in_bb", 0.0);
                    }
                }
                self.prompt = format!(
                    "You are {} with {stack:.1} bb, {} players left. Your move?",
                    string(&self.view, "pos"),
                    int(&self.view, "players_left", 0)
                );
                self.open = true;
            }
            Tag::Icm {
                trainer: true,
                seq,
                model,
            } if *seq == self.seq => self.equity.take(model, r),
            _ => {}
        }
    }

    fn answer(&mut self, k: usize) {
        if !self.open {
            return;
        }
        self.open = false;
        let opts = arr(&self.advice, "options");
        let best = opts.iter().map(|o| num(o, "prob", 0.0)).fold(0.0, f64::max);
        let mine = num(&opts[k], "prob", 0.0);
        let agree = mine >= 0.5 * best; // a move the model plays often enough to count as its own
        self.asked += 1;
        self.agreed += u32::from(agree);
        self.prob_sum += mine;
        self.verdict = Some(k);
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, c: &Client, pal: &Palette, dark: bool) {
        ui.horizontal(|ui| {
            ui.label(
                "Pre-flop tournament spots, 6 to 9 players at 8-30bb with ICM payouts: play your move, then see the model's.",
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if primary(ui, pal, "Next spot").clicked() {
                    self.deal(c);
                }
                if ui.button("Reset score").clicked() {
                    self.asked = 0;
                    self.agreed = 0;
                    self.prob_sum = 0.0;
                }
                egui::ComboBox::from_id_salt("trainer_model").selected_text(self.model.clone()).show_ui(ui, |ui| {
                    for m in &self.models {
                        ui.selectable_value(&mut self.model, m.clone(), m);
                    }
                });
                ui.label("Model");
            });
        });
        let h = ui.available_height();
        card(ui, pal, "", |ui| {
            table_view(
                ui,
                &self.view,
                dark,
                false,
                Vec2::new(ui.available_width(), (h * 0.55 - 40.0).max(300.0)),
            );
        });
        ui.label(RichText::new(&self.prompt).size(15.0));
        let mut pick = None;
        ui.horizontal(|ui| {
            if self.open {
                for (k, o) in arr(&self.advice, "options").iter().enumerate() {
                    let label = string(o, "label");
                    let b = if string(o, "action") != "fold" {
                        primary(ui, pal, &label)
                    } else {
                        ui.button(label)
                    };
                    if b.clicked() {
                        pick = Some(k);
                    }
                }
            }
        });
        if let Some(k) = pick {
            self.answer(k);
        }
        let w = ui.available_width();
        let hh = ui.available_height();
        ui.horizontal_top(|ui| {
            card_sized(ui, pal, "The model", Vec2::new(w * 0.75 - 8.0, hh), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("trainer_v")
                    .show(ui, |ui| {
                        let Some(k) = self.verdict else { return };
                        let opts = arr(&self.advice, "options");
                        let best = opts.iter().map(|o| num(o, "prob", 0.0)).fold(0.0, f64::max);
                        let mine = num(&opts[k], "prob", 0.0);
                        let agree = mine >= 0.5 * best;
                        let text = if agree {
                            "The model plays this too.".to_string()
                        } else {
                            format!(
                                "The model plays this {}% of the time.",
                                (mine * 100.0 + 0.5) as i64
                            )
                        };
                        ui.label(RichText::new(text).size(15.0).strong().color(if agree {
                            pal.win
                        } else {
                            pal.loss
                        }));
                        advice_bars(ui, pal, opts, Some(k));
                        self.equity.show(ui, pal, "trainer_equity");
                    });
            });
            card_sized(
                ui,
                pal,
                "Your score",
                Vec2::new(ui.available_width(), hh),
                |ui| {
                    if self.asked == 0 {
                        ui.label("No spots yet.");
                    } else {
                        let a = f64::from(self.asked);
                        ui.label(format!(
                        "{} spots\n{} agreed ({}%)\naverage model probability of your moves: {}%",
                        self.asked,
                        self.agreed,
                        (100.0 * f64::from(self.agreed) / a + 0.5) as i64,
                        (100.0 * self.prob_sum / a + 0.5) as i64
                    ));
                    }
                },
            );
        });
    }
}

// ---- Opponents ----

const STATS: [(&str, &str); 7] = [
    ("hands", "Hands"),
    ("vpip", "VPIP %"),
    ("pfr", "Pre-flop raise %"),
    ("threebet", "3-bet %"),
    ("fold_to_cbet", "Fold to c-bet %"),
    ("aggression", "Aggression"),
    ("went_to_showdown", "Showdown %"),
];

pub struct OpponentsPage {
    platforms: Vec<String>,
    platform: String,
    players: Map<String, Value>,
    order: Vec<String>,
    sort: (usize, bool), // column, descending
    selected: Option<String>,
    like: Option<Vec<(String, f64)>>,
}

impl OpponentsPage {
    pub fn new() -> OpponentsPage {
        OpponentsPage {
            platforms: vec![],
            platform: String::new(),
            players: Map::new(),
            order: vec![],
            sort: (1, true),
            selected: None,
            like: None,
        }
    }

    pub fn reload(&self, c: &Client) {
        c.get("/v1/opponents", Tag::Opponents);
    }

    fn show_platform(&self, c: &Client) {
        if self.platform.is_empty() {
            return;
        }
        c.get(
            format!("/v1/opponents?platform={}", pct(&self.platform)),
            Tag::OpponentsPlatform(self.platform.clone()),
        );
    }

    fn cell(&self, name: &str, col: usize) -> f64 {
        let s = &self.players[name];
        match col {
            1..=7 => num(s, STATS[col - 1].0, -1.0),
            _ => 0.0,
        }
    }

    fn resort(&mut self) {
        let (col, desc) = self.sort;
        let mut names: Vec<String> = self.players.keys().cloned().collect();
        names.sort_by(|a, b| {
            let o = match col {
                0 => a.cmp(b),
                8 => type_text(&self.players[a]).cmp(&type_text(&self.players[b])),
                _ => self.cell(a, col).total_cmp(&self.cell(b, col)),
            };
            if desc {
                o.reverse()
            } else {
                o
            }
        });
        self.order = names;
    }

    pub fn on_reply(&mut self, r: &Reply, c: &Client) {
        if !r.err.is_empty() {
            return;
        }
        match &r.tag {
            Tag::Opponents => {
                self.platforms = arr(&r.body, "platforms")
                    .iter()
                    .map(|p| string(p, "platform"))
                    .collect();
                if !self.platforms.contains(&self.platform) {
                    self.platform = self.platforms.first().cloned().unwrap_or_default();
                }
                self.show_platform(c);
            }
            Tag::OpponentsPlatform(p) if *p == self.platform => {
                self.players = r
                    .body
                    .get("players")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                self.sort = (1, true);
                self.resort();
            }
            Tag::OpponentsLike { platform, player }
                if *platform == self.platform && Some(player) == self.selected.as_ref() =>
            {
                self.like = Some(
                    arr(&r.body, "like")
                        .iter()
                        .map(|o| (string(o, "player"), num(o, "similarity", 0.0)))
                        .collect(),
                );
            }
            _ => {}
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, c: &Client, pal: &Palette) {
        ui.horizontal(|ui| {
            ui.label("Platform");
            let before = self.platform.clone();
            egui::ComboBox::from_id_salt("opp_platform").selected_text(self.platform.clone()).width(180.0).show_ui(
                ui,
                |ui| {
                    for p in &self.platforms {
                        ui.selectable_value(&mut self.platform, p.clone(), p);
                    }
                },
            );
            if before != self.platform {
                self.selected = None;
                self.show_platform(c);
            }
            ui.label(
                "Every opponent Kestrel has met, kept across sessions. Statistics only: Kestrel does not yet change its \
                 play on them.",
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Reload").clicked() {
                    self.reload(c);
                }
            });
        });
        let h = ui.available_height();
        let w = ui.available_width();
        let mut pick = None;
        card_sized(ui, pal, "Opponents", Vec2::new(w, h * 0.7), |ui| {
            let mut sort_by = None;
            TableBuilder::new(ui)
                .id_salt("opp_table")
                .striped(true)
                .sense(egui::Sense::click())
                .columns(Column::remainder().at_least(60.0), 9)
                .header(22.0, |mut row| {
                    for (k, name) in ["Player"]
                        .iter()
                        .chain(STATS.iter().map(|s| &s.1))
                        .chain(["Type"].iter())
                        .enumerate()
                    {
                        row.col(|ui| {
                            let mark = if self.sort.0 == k {
                                if self.sort.1 {
                                    " (high first)"
                                } else {
                                    " (low first)"
                                }
                            } else {
                                ""
                            };
                            if ui
                                .button(RichText::new(format!("{name}{mark}")).strong())
                                .clicked()
                            {
                                sort_by = Some(k);
                            }
                        });
                    }
                })
                .body(|body| {
                    body.rows(20.0, self.order.len(), |mut row| {
                        let name = &self.order[row.index()];
                        row.set_selected(self.selected.as_ref() == Some(name));
                        row.col(|ui| {
                            ui.label(name);
                        });
                        for k in 1..=7 {
                            let x = self.cell(name, k);
                            row.col(|ui| {
                                ui.label(if x < 0.0 {
                                    "–".to_string()
                                } else {
                                    crate::util::variant(&json!(x))
                                });
                            });
                        }
                        row.col(|ui| {
                            ui.label(type_text(&self.players[name]));
                        });
                        if row.response().clicked() {
                            pick = Some(name.clone());
                        }
                    });
                });
            if let Some(k) = sort_by {
                self.sort = if self.sort.0 == k {
                    (k, !self.sort.1)
                } else {
                    (k, k != 0 && k != 8)
                };
                self.resort();
            }
        });
        if let Some(name) = pick {
            self.like = None;
            c.get(
                format!(
                    "/v1/opponents?platform={}&player={}",
                    pct(&self.platform),
                    pct(&name)
                ),
                Tag::OpponentsLike {
                    platform: self.platform.clone(),
                    player: name.clone(),
                },
            );
            self.selected = Some(name);
        }
        card_sized(
            ui,
            pal,
            "Hands shown",
            Vec2::new(w, ui.available_height()),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("opp_shown")
                    .show(ui, |ui| {
                        let Some(name) = &self.selected else { return };
                        let Some(p) = self.players.get(name) else {
                            return;
                        };
                        let pr = p.get("profile").cloned().unwrap_or(Value::Null);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.label(RichText::new(name).strong());
                            ui.label(": closest type ");
                            ui.label(RichText::new(string(&pr, "type")).strong());
                            ui.label(format!(
                                " (cosine {:.2}), then {} ({:.2}){}",
                                num(&pr, "similarity", 0.0),
                                string(&pr, "runner_up"),
                                num(&pr, "runner_up_similarity", 0.0),
                                if boolean(&pr, "settled", false) {
                                    ""
                                } else {
                                    " — fewer than 30 hands, not settled"
                                }
                            ));
                        });
                        if let Some(like) = &self.like {
                            let text = if like.is_empty() {
                                "no one yet (30 hands needed)".to_string()
                            } else {
                                like.iter()
                                    .map(|(n, s)| format!("{n} {s:.2}"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            };
                            ui.label(format!("Plays most like: {text}"));
                        }
                        ui.label(RichText::new("The last hands shown").strong());
                        for v in arr(p, "shown") {
                            ui.label(
                                RichText::new(format!(
                                    "{}  |  {}",
                                    joined(v, "cards"),
                                    joined(v, "board")
                                ))
                                .monospace(),
                            );
                        }
                    });
            },
        );
    }
}

fn type_text(s: &Value) -> String {
    let pr = s.get("profile").cloned().unwrap_or(Value::Null);
    if boolean(&pr, "settled", false) {
        format!("{} {:.2}", string(&pr, "type"), num(&pr, "similarity", 0.0))
    } else {
        format!("({})", string(&pr, "type"))
    }
}

/// percent-encoding for a query value (QUrl::toPercentEncoding: unreserved characters stay)
pub fn pct(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cards_however_they_are_typed() {
        let want = vec![json!("Ah"), json!("Kd")];
        assert_eq!(cards_of("Ah Kd"), want);
        assert_eq!(cards_of("AhKd"), want);
        assert_eq!(cards_of("Ah, Kd"), want);
        assert_eq!(cards_of("Ah K"), vec![json!("Ah")]); // a half card is dropped
        assert!(cards_of("").is_empty());
    }

    #[test]
    fn percent_encodes_query_values() {
        assert_eq!(pct("acpc-slumbot"), "acpc-slumbot");
        assert_eq!(pct("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
    }

    fn review(lines: &[&str]) -> ReviewPage {
        let dir = std::env::temp_dir().join(format!(
            "kestrel-app-review-{}-{}",
            std::process::id(),
            lines.len()
        ));
        let s = dir.join("s1");
        std::fs::create_dir_all(&s).unwrap();
        std::fs::write(s.join("hands.jsonl"), lines.join("\n")).unwrap();
        let mut p = ReviewPage {
            dir: dir.to_string_lossy().into_owned(),
            sessions: vec![],
            session: None,
            lines: vec![],
            rows: vec![],
            hand: None,
            summary: String::new(),
            luck: None,
        };
        p.reload();
        let _ = std::fs::remove_dir_all(&dir);
        p
    }

    #[test]
    fn review_sums_heads_up_hands_with_a_confidence_interval() {
        let p = review(&[
            r#"{"hole": ["Ah", "Kd"], "action": "b200c/", "result_bb": 2.0}"#,
            "not json",
            r#"{"hole": ["7c", "2d"], "action": "f", "result_bb": -1.0}"#,
        ]);
        assert_eq!(p.lines.len(), 2); // the broken line is skipped
        assert_eq!(p.rows[0], "#1  Ah Kd  b200c/   +2.0 bb");
        assert_eq!(p.hand, Some(1)); // the last hand is shown
                                     // mean 0.5 bb, sd 1.5, half-width 1.96 * 1.5 / sqrt 2 = 2.079 bb: in bb/100
        assert_eq!(
            p.summary,
            "2 hands · +1.0 bb · +50.0 bb/100 [-157.9, +257.9]"
        );
    }

    #[test]
    fn review_scores_practice_hands_by_your_seat_only() {
        let p = review(&[
            r#"{"results": [{"name": "K1", "result_bb": 3}], "log": [{}, {}]}"#,
            r#"{"results": [{"name": "you", "you": true, "hole": ["Ah", "Ad"], "result_bb": -2}], "log": [{}]}"#,
        ]);
        assert_eq!(p.rows[0], "#1    2 actions");
        assert_eq!(p.rows[1], "#2  AhAd  1 actions   -2.0 bb");
        assert!(p.summary.starts_with("1 hands · -2.0 bb"), "{}", p.summary);
        let none = review(&[r#"{"results": [{"name": "K1", "result_bb": 3}], "log": []}"#]);
        assert_eq!(none.summary, "1 hands (practice, Kestrel in every seat)");
    }
}
