//! Kestrel's desktop app: the web app's screens as a native window (tables, models, connectors, settings, the log,
//! and the study pages), a client of kestreld's local API. It starts kestreld when none is running.
//! `kestrel-app --tab NAME` opens on a tab.

mod client;
mod results;
mod study;
mod table_view;
mod theme;
mod util;
mod widgets;

use std::collections::{BTreeMap, HashMap, HashSet};

use eframe::egui::{self, Color32, Key, RichText, Vec2};
use egui_extras::{Column, TableBuilder};
use serde_json::{json, Map, Value};

use client::{
    connectors_dir, models_dir, read_settings, settings_path, write_settings, Client, Msg, Reply,
    Run, Tag,
};
use results::ResultsPage;
use study::{hand_log, OpponentsPage, ReviewPage, SpotPage, TrainerPage};
use table_view::table_view;
use theme::{palette, Palette};
use util::{arr, boolean, int, num, sign, string, string_or};
use widgets::{card, card_sized, decision_bars, muted, primary};

const LOGO: &[u8] = include_bytes!("../assets/logo-mark-256.png");

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Tables,
    Results,
    Review,
    Spot,
    Trainer,
    Opponents,
    Models,
    Connectors,
    Settings,
    Log,
}

const TABS: [(Tab, &str); 10] = [
    (Tab::Tables, "Tables"),
    (Tab::Results, "Results"),
    (Tab::Review, "Review"),
    (Tab::Spot, "Spot study"),
    (Tab::Trainer, "Trainer"),
    (Tab::Opponents, "Opponents"),
    (Tab::Models, "Models"),
    (Tab::Connectors, "Connectors"),
    (Tab::Settings, "Settings"),
    (Tab::Log, "Log"),
];

/// what a Yes does
enum Then {
    StopKestrel,
    Install(String),
    AddConnector(String),
    ReplaceConnector(String, String),
    NewToken,
    SaveAfterLan,
    Restart,
    ResetTable(i64),
    RestartSession(i64),
}

/// message boxes always show plain text: output from kestreld, connector files or the server is never markup
enum Dialog {
    Info(String),
    Warn(String),
    Ask(String, Then),
}

struct NewTable {
    conn: String,
    model: String,
    solver: String,
    hands: i64,
    tours: i64,
    observe: bool,
}

struct NewPractice {
    model: String,
    players: i64,
    avg: i64,
    hands: i64,
    pace: i64,
    human: bool,
}

/// the settings page's fields (settings.json, applied by restarting the server)
#[derive(Default)]
struct Settings {
    port: i64,
    ws_port: i64,
    lan: bool,
    resolve_iters: i64,
    search_samples: i64,
    resolve_floor: bool,
    ts_threads: i64,
    ts_bin: String,
    ts_res: String,
    sessions_dir: String,
    db: String,
    pack: String,
    default_model: String,
    links: String,
}

struct App {
    client: Client,
    dark: bool,
    tab: Tab,
    logo: egui::TextureHandle,
    dialogs: Vec<Dialog>,
    started_at: std::time::Instant,
    tried_start: bool,
    // tables
    tables: BTreeMap<i64, Value>,
    state: HashMap<i64, Value>,
    /// observe sessions only: the latest paper-trading scoreboard per table (its own slot, so a
    /// normal event never clobbers it)
    score: HashMap<i64, Value>,
    selected: Option<i64>,
    grid: bool,
    advice: bool,
    /// a size of the person's own at their turn, in bb, and the turn it was typed for
    custom_to: (String, f64),
    new_table: Option<NewTable>,
    new_practice: Option<NewPractice>,
    // models, connectors, settings, log
    models: Vec<Value>,
    solvers: Vec<Value>,
    connectors: Vec<Value>,
    conn_selected: Option<usize>,
    settings: Settings,
    settings_note: String,
    log: Vec<String>,
    // study
    review: ReviewPage,
    spot: SpotPage,
    trainer: TrainerPage,
    opponents: OpponentsPage,
    results: ResultsPage,
}

/// big blinds as "4" or "4.5"
fn fmt_bb(x: f64) -> String {
    let r = (x * 10.0).round() / 10.0;
    if (r - r.round()).abs() < 1e-9 {
        format!("{r:.0}")
    } else {
        format!("{r:.1}")
    }
}

fn names(a: &[Value], keep: impl Fn(&Value) -> bool) -> Vec<String> {
    a.iter()
        .filter(|v| keep(v))
        .map(|v| string(v, "name"))
        .collect()
}

fn mkdirs(p: &str) {
    let _ = std::fs::create_dir_all(p);
}

/// render the paper-trading scoreboard (the four honest metrics) for an observe session
fn scoreboard(ui: &mut egui::Ui, p: &Palette, s: &Value) {
    let f1 = |v: &Value| {
        v.as_f64()
            .map(|x| format!("{x:.2}"))
            .unwrap_or_else(|| "–".into())
    };
    let pct = |v: &Value| {
        v.as_f64()
            .map(|x| format!("{:.0}%", x * 100.0))
            .unwrap_or_else(|| "–".into())
    };
    ui.add_space(10.0);
    ui.separator();
    ui.label(RichText::new("Paper-trading scoreboard").strong());
    ui.label(muted(
        p,
        format!(
            "{} hands · {} decisions",
            int(s, "hands", 0),
            int(s, "decisions", 0)
        ),
    ));

    let ag = &s["agreement"];
    ui.label(format!("Agreement: {}", pct(&ag["rate"])));
    ui.label(muted(
        p,
        format!(
            "agree {} · disagree {} · unknown {} · type-only {}",
            int(ag, "agree", 0),
            int(ag, "disagree", 0),
            int(ag, "unknown", 0),
            int(ag, "type_only", 0),
        ),
    ));

    let ev = &s["self_ev_bb"];
    ui.label(format!(
        "Kestrel's own EV estimate: {} bb (n={})",
        f1(&ev["mean"]),
        int(ev, "n", 0)
    ));

    let rz = &s["realized"];
    ui.label(format!(
        "Realized (concordant hands): {} bb over {} hands",
        f1(&rz["bb"]),
        int(rz, "concordant_hands", 0),
    ));
    ui.label(muted(
        p,
        format!(
            "{} fully size-verified (rest matched on action type only)",
            int(rz, "exact_hands", 0)
        ),
    ));

    let sd = &s["solver_delta"];
    ui.label(format!(
        "Re-solve vs blueprint: resolved {} · per-spot EV Δ {} bb",
        pct(&sd["resolved_rate"]),
        f1(&sd["per_spot_mean_bb"]),
    ));
    ui.label(muted(
        p,
        format!(
            "population EV {} bb · per-spot n={}",
            f1(&sd["population_ev_bb"]),
            int(sd, "per_spot_n", 0)
        ),
    ));
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, tab: Option<String>) -> App {
        // light unless the user picked dark (as the web app)
        let dark = cc
            .storage
            .and_then(|s| eframe::get_value::<bool>(s, "dark"))
            .unwrap_or(false);
        theme::apply(&cc.egui_ctx, dark);
        let icon = eframe::icon_data::from_png_bytes(LOGO).expect("the logo is a PNG");
        let logo = cc.egui_ctx.load_texture(
            "logo",
            egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            ),
            egui::TextureOptions::LINEAR,
        );
        let mut app = App {
            client: Client::new(cc.egui_ctx.clone()),
            dark,
            tab: Tab::Tables,
            logo,
            dialogs: vec![],
            started_at: std::time::Instant::now(),
            tried_start: false,
            tables: BTreeMap::new(),
            state: HashMap::new(),
            score: HashMap::new(),
            selected: None,
            grid: false,
            advice: false,
            custom_to: (String::new(), 0.0),
            new_table: None,
            new_practice: None,
            models: vec![],
            solvers: vec![],
            connectors: vec![],
            conn_selected: None,
            settings: Settings::default(),
            settings_note: String::new(),
            log: vec![],
            review: ReviewPage::new(),
            spot: SpotPage::new(),
            trainer: TrainerPage::new(),
            opponents: OpponentsPage::new(),
            results: ResultsPage::new(),
        };
        if let Some(t) = tab {
            if let Some((k, _)) = TABS.iter().find(|(_, n)| n.eq_ignore_ascii_case(&t)) {
                app.tab = *k;
            }
        }
        app.load_settings();
        app
    }

    fn pal(&self) -> Palette {
        palette(self.dark)
    }

    fn warn(&mut self, t: impl Into<String>) {
        self.dialogs.push(Dialog::Warn(t.into()));
    }

    fn info(&mut self, t: impl Into<String>) {
        self.dialogs.push(Dialog::Info(t.into()));
    }

    fn ask(&mut self, t: impl Into<String>, then: Then) {
        self.dialogs.push(Dialog::Ask(t.into(), then));
    }

    fn log_line(&mut self, line: String) {
        self.log.push(line);
        if self.log.len() > 5000 {
            self.log.drain(..self.log.len() - 5000);
        }
    }

    fn playing(&self) -> usize {
        self.tables
            .values()
            .filter(|t| string(t, "status") == "playing")
            .count()
    }

    fn set_online(&mut self, online: bool) {
        if online {
            self.refresh_tables();
            self.refresh_models();
            self.refresh_connectors();
            self.load_settings();
            self.opponents.reload(&self.client);
            self.results.reload(&self.client);
        }
    }

    fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.dark = !self.dark;
        theme::apply(ctx, self.dark);
    }

    // ---- the server's answers ----

    fn drain(&mut self) {
        while let Ok(m) = self.client.rx.try_recv() {
            match m {
                Msg::Reply(r) => self.on_reply(r),
                Msg::Event(e) => self.on_event(e),
                Msg::Log(l) => self.log_line(l),
                Msg::StreamEnded => self.client.stream_ended(),
                Msg::Ran(what, code, out) => self.on_ran(what, code, out),
            }
        }
    }

    fn on_reply(&mut self, r: Reply) {
        match r.tag.clone() {
            Tag::Health => {
                if let Some(up) = self.client.on_health(&r) {
                    self.set_online(up);
                }
            }
            Tag::Sessions => {
                if !r.err.is_empty() {
                    return;
                }
                // the server's list is the whole truth: a table it no longer reports has ended
                let live: HashSet<i64> = arr(&r.body, "sessions")
                    .iter()
                    .map(|t| int(t, "id", 0))
                    .collect();
                self.tables.retain(|id, _| live.contains(id));
                self.state.retain(|id, _| live.contains(id));
                self.score.retain(|id, _| live.contains(id));
                for t in arr(&r.body, "sessions") {
                    let id = int(t, "id", 0);
                    self.tables.insert(id, t.clone());
                    if !self.state.contains_key(&id) {
                        // a table that started before this window: its current state, as the web app loads it
                        self.client
                            .get(format!("/v1/sessions/{id}"), Tag::SessionState(id));
                    }
                }
                if self.selected.is_none_or(|s| !self.tables.contains_key(&s)) {
                    self.selected = self.tables.keys().next_back().copied();
                }
            }
            Tag::SessionState(id) => {
                if r.err.is_empty() && !self.state.contains_key(&id) {
                    self.state
                        .insert(id, r.body.get("state").cloned().unwrap_or(json!({})));
                    // seed the paper-trading scoreboard for a table that started before this window
                    if let Some(sc) = r.body.get("score").filter(|v| !v.is_null()) {
                        self.score.insert(id, sc.clone());
                    }
                }
            }
            Tag::Engines => {
                if !r.err.is_empty() {
                    return;
                }
                self.models = arr(&r.body, "models").clone();
                self.solvers = arr(&r.body, "solvers").clone();
                let nine = names(&self.models, |m| int(m, "players", 0) == 9);
                self.spot.set_models(nine.clone());
                self.trainer.set_models(nine, &self.client);
            }
            Tag::Connectors => {
                if r.err.is_empty() {
                    self.connectors = arr(&r.body, "connectors").clone();
                }
            }
            Tag::Network => {
                let links: Vec<String> = arr(&r.body, "links")
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
                self.settings.links = if links.is_empty() {
                    "this computer only".into()
                } else {
                    links.join("\n")
                };
            }
            Tag::StopTable | Tag::NewSession => {
                if !r.err.is_empty() {
                    self.warn(r.err.clone());
                }
                self.refresh_tables();
            }
            Tag::ResetTable | Tag::RestartSession => {
                if !r.err.is_empty() {
                    self.warn(r.err.clone());
                } else {
                    // the old table has left the server's list: show the new one in its place
                    self.selected = Some(int(&r.body, "id", 0));
                    self.grid = false;
                }
                self.refresh_tables();
            }
            Tag::NewPractice { human } => {
                if !r.err.is_empty() {
                    self.warn(r.err.clone());
                } else if human {
                    let _ = open::that(format!("{}/", self.client.base()));
                }
                self.refresh_tables();
            }
            Tag::Act(id) => {
                if !r.err.is_empty() {
                    // the move was refused, so the turn is still the player's: bring the buttons back
                    if let Some(Value::Object(s)) = self.state.get_mut(&id) {
                        if s.get("type").and_then(Value::as_str) == Some("practice_waiting") {
                            s.insert("type".into(), json!("practice_your_turn"));
                        }
                    }
                    self.warn(r.err.clone());
                }
            }
            Tag::Shutdown => {
                if !r.err.is_empty() {
                    self.log_line(format!("stop: {}", r.err));
                }
            }
            Tag::Opponents | Tag::OpponentsPlatform(_) | Tag::OpponentsLike { .. } => {
                self.opponents.on_reply(&r, &self.client)
            }
            Tag::Results(_) => self.results.on_reply(&r),
            Tag::SpotDecide(_) | Tag::Icm { trainer: false, .. } => self.spot.on_reply(&r),
            Tag::TrainerDecide(_) | Tag::Icm { trainer: true, .. } => self.trainer.on_reply(&r),
        }
    }

    fn on_event(&mut self, e: Value) {
        let Some(id) = e.get("table").and_then(Value::as_i64) else {
            return;
        };
        let kind = string(&e, "type");
        if kind == "table" || kind == "db_errors" {
            return self.refresh_tables();
        }
        if kind == "observe_score" {
            // its own slot — never the single last-event state
            self.score.insert(id, e);
            return;
        }
        if matches!(kind.as_str(), "hand" | "practice_hand" | "tournament") {
            if let Some(Value::Object(t)) = self.tables.get_mut(&id) {
                for k in ["hands", "bb100", "db_errors"] {
                    if let Some(v) = e.get(k) {
                        t.insert(k.into(), v.clone());
                    }
                }
            }
            self.state.insert(id, e);
            return self.refresh_tables(); // the list's counts
        }
        self.state.insert(id, e);
    }

    fn on_ran(&mut self, what: Run, code: i32, out: String) {
        let out_t = out.trim().to_string();
        match what {
            Run::InstallModel => {
                if code == 0 {
                    self.info(out_t);
                } else {
                    self.warn(out_t);
                }
                self.refresh_models();
            }
            Run::Check => {
                if code == 0 {
                    self.info(out_t);
                } else {
                    self.warn(out_t);
                }
            }
            Run::CheckThenAdd(f) => {
                // checked before it is copied: a broken file never reaches the folder
                if code != 0 {
                    self.warn(format!("This connector has a problem:\n\n{out_t}"));
                } else {
                    self.ask(format!("{out_t}\n\nAdd it?"), Then::AddConnector(f));
                }
            }
            Run::Luck => self.review.on_luck(out),
        }
    }

    fn yes(&mut self, then: Then) {
        match then {
            Then::StopKestrel => self.client.shutdown(),
            Then::Install(f) => self.client.run_kestreld(
                vec!["models".into(), "install".into(), f],
                Run::InstallModel,
            ),
            Then::AddConnector(f) => {
                mkdirs(&connectors_dir());
                let name = std::path::Path::new(&f)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let to = format!("{}/{name}", connectors_dir());
                if std::path::Path::new(&to).exists() {
                    self.ask(
                        format!("{name} is already there. Replace it?"),
                        Then::ReplaceConnector(f, to),
                    );
                } else {
                    self.copy_connector(&f, &to);
                }
            }
            Then::ReplaceConnector(f, to) => {
                let _ = std::fs::remove_file(&to);
                self.copy_connector(&f, &to);
            }
            Then::NewToken => {
                let _ = std::fs::remove_file(format!("{}/token", client::config_dir()));
                self.client.restart_server();
            }
            Then::SaveAfterLan => self.save_settings(true),
            Then::Restart => self.client.restart_server(),
            Then::ResetTable(id) => self.client.post(
                format!("/v1/practice/{id}/reset"),
                json!({}),
                Tag::ResetTable,
            ),
            Then::RestartSession(id) => self.client.post(
                format!("/v1/sessions/{id}/restart"),
                json!({}),
                Tag::RestartSession,
            ),
        }
    }

    fn copy_connector(&mut self, f: &str, to: &str) {
        if std::fs::copy(f, to).is_err() {
            self.warn(format!("Could not copy it to {to}"));
        }
        self.refresh_connectors();
    }

    fn refresh_tables(&self) {
        self.client.get("/v1/sessions", Tag::Sessions);
    }

    fn refresh_models(&self) {
        self.client.get("/v1/engines", Tag::Engines);
    }

    fn refresh_connectors(&self) {
        self.client.get("/v1/connectors", Tag::Connectors);
    }

    // ---- the window ----

    fn header(&mut self, ui: &mut egui::Ui) {
        let p = self.pal();
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.logo).fit_to_exact_size(Vec2::splat(30.0)));
            ui.label(RichText::new("Kestrel").size(20.0).strong());
            ui.add_space(16.0);
            let online = self.client.online;
            let (dot, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 5.0, if online { p.win } else { p.loss });
            let owned = self.client.owned();
            ui.label(muted(
                &p,
                if online {
                    format!(
                        "Kestrel is running on {}{}",
                        self.client.base(),
                        if owned { " (started by this app)" } else { "" }
                    )
                } else {
                    "Kestrel is not running".into()
                },
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let theme = ui.add(egui::Button::new("").min_size(Vec2::new(34.0, 26.0)));
                // a half-filled circle: light or dark
                let (c, r) = (theme.rect.center(), 6.5);
                ui.painter().circle_stroke(c, r, egui::Stroke::new(1.5, p.text));
                let half: Vec<egui::Pos2> = (0..=24)
                    .map(|k| {
                        let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * k as f32 / 24.0;
                        egui::pos2(c.x + r * a.cos(), c.y + r * a.sin())
                    })
                    .collect();
                ui.painter().add(egui::Shape::convex_polygon(half, p.text, egui::Stroke::NONE));
                if theme.on_hover_text("Light or dark").clicked() {
                    let ctx = ui.ctx().clone();
                    self.toggle_theme(&ctx);
                }
                if ui.button("Open web app").clicked() {
                    let _ = open::that(format!("{}/", self.client.base()));
                }
                if ui.button(if online { "Stop Kestrel" } else { "Start Kestrel" }).clicked() {
                    if !online {
                        self.client.ensure_server();
                    } else {
                        let playing = self.playing();
                        if playing > 0 {
                            self.ask(
                                format!("{playing} table(s) are playing. Stopping Kestrel stops them. Stop?"),
                                Then::StopKestrel,
                            );
                        } else {
                            self.client.shutdown();
                        }
                    }
                }
            });
        });
    }

    fn tabs(&mut self, ui: &mut egui::Ui) {
        let p = self.pal();
        ui.horizontal(|ui| {
            for (t, name) in TABS {
                let on = self.tab == t;
                let text = RichText::new(name).color(if on { p.text } else { p.muted });
                let r =
                    ui.add(egui::Button::new(if on { text.strong() } else { text }).frame(false));
                if on {
                    let b = r.rect;
                    ui.painter().line_segment(
                        [b.left_bottom(), b.right_bottom()],
                        egui::Stroke::new(2.0, p.accent),
                    );
                }
                if r.clicked() {
                    if t == Tab::Results && self.tab != t {
                        self.results.reload(&self.client);
                    }
                    self.tab = t;
                }
            }
        });
    }

    // ---- Tables: every table, live ----

    fn tables_page(&mut self, ui: &mut egui::Ui) {
        let p = self.pal();
        egui::Panel::left("tables_left")
            .resizable(true)
            .default_size(280.0)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if primary(ui, &p, "New table").clicked() {
                        self.open_new_table();
                    }
                    if ui.button("Practice tournament").clicked() {
                        self.open_new_practice();
                    }
                });
                let h = ui.available_height();
                card_sized(ui, &p, "Tables", Vec2::new(ui.available_width(), h), |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("tables_list")
                        .show(ui, |ui| {
                            for (id, t) in &self.tables {
                                let practice = string(t, "kind") == "practice";
                                let name = if practice {
                                    format!(
                                        "Practice · {} · {}-max",
                                        string(t, "model"),
                                        int(t, "players", 9)
                                    )
                                } else {
                                    format!("{} · {}", string(t, "connector"), string(t, "model"))
                                };
                                let line = format!(
                                    "#{id}  {name}\n{} · {} hands{}",
                                    string(t, "status"),
                                    int(t, "hands", 0),
                                    if practice {
                                        String::new()
                                    } else {
                                        format!(" · {} bb/100", sign(num(t, "bb100", 0.0)))
                                    }
                                );
                                if ui
                                    .selectable_label(self.selected == Some(*id), line)
                                    .clicked()
                                {
                                    self.selected = Some(*id);
                                    self.grid = false;
                                }
                            }
                        });
                });
            });
        ui.horizontal(|ui| {
            if ui.selectable_label(!self.grid, "Screen").clicked() {
                self.grid = false;
            }
            if ui.selectable_label(self.grid, "Grid").clicked() {
                self.grid = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Stop table").clicked() {
                    if let Some(id) = self.selected {
                        self.client
                            .del(format!("/v1/sessions/{id}"), Tag::StopTable);
                    }
                }
                let practice = self
                    .selected
                    .and_then(|id| self.tables.get(&id))
                    .is_some_and(|t| string(t, "kind") == "practice");
                let reset = ui
                    .add_enabled(practice, egui::Button::new("Reset table"))
                    .on_hover_text("Start this practice table again: same settings, fresh stacks; its hands are kept");
                if reset.clicked() {
                    if let Some(id) = self.selected {
                        self.ask(
                            format!("Reset practice table #{id}? It stops and starts again with the same settings and fresh stacks. Its hands so far stay in Results."),
                            Then::ResetTable(id),
                        );
                    }
                }
                // the server says which connectors restart: HTTP and WebSocket study platforms, never desktop or VNC
                let restartable = self
                    .selected
                    .and_then(|id| self.tables.get(&id))
                    .filter(|t| string(t, "kind") == "session")
                    .is_some_and(|t| {
                        let name = string(t, "connector");
                        self.connectors.iter().any(|c| {
                            string(c, "name") == name && c.get("restart").and_then(Value::as_bool) == Some(true)
                        })
                    });
                let restart = ui
                    .add_enabled(restartable, egui::Button::new("Restart session"))
                    .on_hover_text("Stop this session and start a new one with the same venue, model, solver and hands; its hands are kept");
                if restart.clicked() {
                    if let Some(id) = self.selected {
                        self.ask(
                            format!("Restart session #{id}? It stops and a new session starts with the same venue, model, solver and number of hands. Its hands so far stay in Results."),
                            Then::RestartSession(id),
                        );
                    }
                }
            });
        });
        if self.grid {
            self.grid_view(ui, &p);
        } else {
            self.screen(ui, &p);
        }
    }

    /// every table at once
    fn grid_view(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let cols = if self.tables.len() > 4 { 3 } else { 2 };
        let w = (ui.available_width() - 12.0 * (cols as f32 - 1.0)) / cols as f32;
        let mut go = None;
        egui::ScrollArea::vertical().id_salt("grid").show(ui, |ui| {
            let ids: Vec<i64> = self.tables.keys().copied().collect();
            for row in ids.chunks(cols) {
                ui.horizontal_top(|ui| {
                    for id in row {
                        let t = &self.tables[id];
                        ui.allocate_ui(Vec2::new(w, 300.0), |ui| {
                            ui.set_width(w);
                            ui.vertical(|ui| {
                                let what = if string(t, "kind") == "practice" {
                                    format!("practice {}", string(t, "model"))
                                } else {
                                    string(t, "connector")
                                };
                                ui.label(format!("#{id} · {what} · {} hands", int(t, "hands", 0)));
                                let e = self.state.get(id).cloned().unwrap_or(Value::Null);
                                card(ui, p, "", |ui| {
                                    let r = table_view(
                                        ui,
                                        &e,
                                        self.dark,
                                        true,
                                        Vec2::new(ui.available_width(), 240.0),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                    if r.clicked() {
                                        go = Some(*id);
                                    }
                                });
                            });
                        });
                    }
                });
                ui.add_space(12.0);
            }
        });
        if let Some(id) = go {
            self.selected = Some(id);
            self.grid = false;
        }
    }

    /// one table: drawn, with this hand's log and Kestrel's decision beside it
    fn screen(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let Some(id) = self.selected.filter(|id| self.tables.contains_key(id)) else {
            card(ui, p, "", |ui| {
                table_view(
                    ui,
                    &Value::Null,
                    self.dark,
                    false,
                    Vec2::new(ui.available_width(), 360.0),
                );
            });
            ui.label(muted(
                p,
                "No table yet. Start one with New table or a practice tournament.",
            ));
            return;
        };
        let t = self.tables[&id].clone();
        let e = self.state.get(&id).cloned().unwrap_or(json!({}));
        let your_turn = string(&e, "type") == "practice_your_turn";
        let h = ui.available_height() - if your_turn { 44.0 } else { 0.0 };
        card(ui, p, "", |ui| {
            table_view(
                ui,
                &e,
                self.dark,
                false,
                Vec2::new(ui.available_width(), (h * 0.6 - 40.0).max(240.0)),
            );
        });

        // your move (practice, your seat)
        if your_turn {
            let mut act = None;
            ui.horizontal(|ui| {
                ui.label(format!(
                    "Your move · {} · pot {:.1} bb",
                    string(&e, "pos"),
                    num(&e, "pot_bb", 0.0)
                ));
                let best = arr(&e, "choices")
                    .iter()
                    .map(|c| num(c, "advice", 0.0))
                    .fold(0.0, f64::max);
                for c in arr(&e, "choices") {
                    let mut text = string(c, "label");
                    if self.advice {
                        text += &format!("  {}%", (num(c, "advice", 0.0) * 100.0 + 0.5) as i64);
                    }
                    let slot = int(c, "slot", 0);
                    let b = if slot != 0 {
                        egui::Button::new(RichText::new(text).color(Color32::WHITE).strong())
                            .fill(p.accent)
                    } else {
                        egui::Button::new(text)
                    };
                    let b = if self.advice && num(c, "advice", 0.0) == best {
                        b.stroke(egui::Stroke::new(2.0, p.accent2))
                    } else {
                        b
                    };
                    if ui.add(b).clicked() {
                        act = Some(slot);
                    }
                }
                ui.checkbox(&mut self.advice, "Kestrel's advice");
            });
            // sizes beyond the model's: the server's presets, and an amount of one's own clamped to the legal range
            let mut to_bb = None;
            let r = e.get("raise").filter(|r| !arr(r, "sizes").is_empty());
            if let Some(r) = r {
                let (lo, hi) = (num(r, "min_bb", 0.0), num(r, "max_bb", 0.0));
                let key = format!(
                    "{id}:{}:{}:{}",
                    int(&e, "hand", 0),
                    int(&e, "street", 0),
                    arr(&e, "log").len()
                );
                if self.custom_to.0 != key {
                    self.custom_to = (key, num(&arr(r, "sizes")[0], "to_bb", lo));
                }
                let bet = r.get("bet").and_then(Value::as_bool) == Some(true);
                ui.horizontal_wrapped(|ui| {
                    ui.label(muted(
                        p,
                        if bet {
                            "Other sizes (bet, bb):"
                        } else {
                            "Other sizes (raise to, bb):"
                        },
                    ));
                    for z in arr(r, "sizes") {
                        let x = num(z, "to_bb", 0.0);
                        if ui
                            .button(format!("{} {}", string(z, "label"), fmt_bb(x)))
                            .clicked()
                        {
                            to_bb = Some(x);
                        }
                    }
                    ui.add(
                        egui::DragValue::new(&mut self.custom_to.1)
                            .range(lo..=hi)
                            .speed(0.5)
                            .max_decimals(1),
                    );
                    let word = if bet { "Bet" } else { "Raise to" };
                    if ui
                        .add(
                            egui::Button::new(RichText::new(word).color(Color32::WHITE).strong())
                                .fill(p.accent),
                        )
                        .clicked()
                    {
                        to_bb = Some(self.custom_to.1.clamp(lo, hi));
                    }
                });
            }
            if let Some(x) = to_bb {
                if let Some(Value::Object(s)) = self.state.get_mut(&id) {
                    s.insert("type".into(), json!("practice_waiting"));
                }
                self.client.post(
                    format!("/v1/practice/{id}/act"),
                    json!({"to_bb": x}),
                    Tag::Act(id),
                );
            }
            if let Some(slot) = act {
                // the buttons go until the next turn
                if let Some(Value::Object(s)) = self.state.get_mut(&id) {
                    s.insert("type".into(), json!("practice_waiting"));
                }
                self.client.post(
                    format!("/v1/practice/{id}/act"),
                    json!({"slot": slot}),
                    Tag::Act(id),
                );
            }
        }

        let w = ui.available_width();
        let hh = ui.available_height();
        ui.horizontal_top(|ui| {
            card_sized(ui, p, "This hand", Vec2::new(w / 2.0 - 6.0, hh), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("hand_log")
                    .show(ui, |ui| {
                        hand_log(ui, &e);
                        if arr(&e, "log").is_empty() {
                            if e.get("action").is_some() {
                                ui.label(RichText::new(string(&e, "action")).monospace());
                            } else {
                                ui.label(muted(p, "–"));
                            }
                        }
                    });
            });
            card_sized(
                ui,
                p,
                "Kestrel's decision",
                Vec2::new(ui.available_width(), hh),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("decision")
                        .show(ui, |ui| self.decision(ui, p, id, &t, &e));
                },
            );
        });
    }

    /// the session, and the last decision with Kestrel's probabilities
    fn decision(&self, ui: &mut egui::Ui, p: &Palette, id: i64, t: &Value, e: &Value) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "#{id} {}",
                    string_or(t, "connector", &string(t, "kind"))
                ))
                .strong(),
            );
            ui.label(muted(
                p,
                format!(
                    "· {} · {} + {} · {} hands",
                    string(t, "status"),
                    string(t, "model"),
                    string_or(t, "solver", "none"),
                    int(t, "hands", 0)
                ),
            ));
        });
        let observe = boolean(e, "observe", false);
        if observe {
            ui.add_space(4.0);
            ui.label(
                RichText::new("● Paper trading — advice only; nothing is sent to the table")
                    .strong(),
            );
        }
        if t.get("bb100").is_some() && string(t, "kind") != "practice" {
            let b = num(t, "bb100", 0.0);
            ui.label(
                RichText::new(format!("{} bb/100", sign(b)))
                    .size(18.0)
                    .strong()
                    .color(if b >= 0.0 { p.win } else { p.loss }),
            );
        }
        let lost = int(t, "db_errors", 0);
        if lost > 0 {
            ui.label(
                RichText::new(format!(
                    "⚠ {lost} database writes failed · hands missing from Results"
                ))
                .color(p.loss),
            );
        }
        let hidden = boolean(e, "hidden", false);
        if !arr(e, "options").is_empty() && !hidden {
            // a heads-up decision's pos is the ACPC seat: 0 the big blind, 1 the small blind (the button)
            let seat = match e.get("pos").and_then(Value::as_i64) {
                Some(0) => "big blind".to_string(),
                Some(1) => "small blind".to_string(),
                _ => string(e, "pos"),
            };
            let who = string_or(e, "name", &seat);
            let pos = if e.get("pos").is_some_and(Value::is_string) && e.get("name").is_some() {
                format!(" · {}", string(e, "pos"))
            } else {
                String::new()
            };
            ui.add_space(6.0);
            ui.label(muted(p, format!("{who}{pos}")));
            if observe {
                ui.label(RichText::new("[ Advice — not executed ]").strong());
            }
            decision_bars(ui, p, e);
            if e.get("value_bb").is_some() {
                ui.label(muted(
                    p,
                    format!("value {} bb", sign(num(e, "value_bb", 0.0))),
                ));
            }
        } else if hidden {
            ui.label(muted(
                p,
                "You play this table: Kestrel's probabilities stay hidden.",
            ));
        }
        if let Some(sc) = self.score.get(&id) {
            scoreboard(ui, p, sc);
        }
    }

    fn open_new_table(&mut self) {
        let conn = self
            .connectors
            .first()
            .map(|c| string(c, "name"))
            .unwrap_or_default();
        self.new_table = Some(NewTable {
            conn,
            model: String::new(),
            solver: String::new(),
            hands: 200,
            tours: 10,
            observe: false,
        });
    }

    fn open_new_practice(&mut self) {
        let model = names(&self.models, |m| boolean(m, "practice", false))
            .first()
            .cloned()
            .unwrap_or_default();
        self.new_practice = Some(NewPractice {
            model,
            players: 9,
            avg: 20,
            hands: 300,
            pace: 1800,
            human: false,
        });
    }

    fn new_table_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut f) = self.new_table.take() else {
            return;
        };
        let players = self
            .connectors
            .iter()
            .find(|c| string(c, "name") == f.conn)
            .map_or(2, |c| int(c, "players", 2));
        let want = if players > 2 { 9 } else { 2 };
        let models = names(&self.models, |m| {
            boolean(m, "available", false) && int(m, "players", 0) == want
        });
        // 9-max solvers say players 9
        let solvers = names(&self.solvers, |s| {
            boolean(s, "available", false)
                && (string(s, "name") == "none" || int(s, "players", 2) == want)
        });
        if !models.contains(&f.model) {
            f.model = models.first().cloned().unwrap_or_default();
        }
        if !solvers.contains(&f.solver) {
            f.solver = solvers.first().cloned().unwrap_or_default();
        }
        // the chosen solver's own note: kestrel-river's says it is unproven against Slumbot; read it before playing
        let solver_about = self
            .solvers
            .iter()
            .find(|s| string(s, "name") == f.solver && f.solver != "none")
            .map(|s| string(s, "about"))
            .unwrap_or_default();
        let mut done = None;
        egui::Modal::new(egui::Id::unique("new_table")).show(ctx, |ui| {
            ui.heading("New table");
            egui::Grid::new("nt")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Connector");
                    combo(
                        ui,
                        "nt_conn",
                        &mut f.conn,
                        &names(&self.connectors, |_| true),
                    );
                    ui.end_row();
                    ui.label("Model");
                    combo(ui, "nt_model", &mut f.model, &models);
                    ui.end_row();
                    ui.label("Solver");
                    combo(ui, "nt_solver", &mut f.solver, &solvers);
                    ui.end_row();
                    if !solver_about.is_empty() {
                        ui.label("");
                        ui.add(
                            egui::Label::new(egui::RichText::new(&solver_about).weak())
                                .wrap_mode(egui::TextWrapMode::Wrap),
                        );
                        ui.end_row();
                    }
                    ui.label("Hands");
                    ui.add(egui::DragValue::new(&mut f.hands).range(1..=1_000_000));
                    ui.end_row();
                    ui.label("Tournaments");
                    ui.add_enabled(
                        players > 2,
                        egui::DragValue::new(&mut f.tours).range(1..=10_000),
                    );
                    ui.end_row();
                    // observe (paper trading) is a desktop-client idea; hide it for heads-up/acpc
                    if players > 2 {
                        ui.label("Observe");
                        ui.checkbox(&mut f.observe, "Paper trading (advise, don't act)");
                        ui.end_row();
                    }
                });
            ok_cancel(ui, &mut done);
        });
        match done {
            Some(true) => self.client.post(
                "/v1/sessions",
                json!({"connector": f.conn, "model": f.model, "solver": f.solver, "hands": f.hands,
                       "tournaments": f.tours, "observe": f.observe}),
                Tag::NewSession,
            ),
            Some(false) => {}
            None => self.new_table = Some(f),
        }
    }

    fn new_practice_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut f) = self.new_practice.take() else {
            return;
        };
        let models = names(&self.models, |m| boolean(m, "practice", false));
        let mut done = None;
        egui::Modal::new(egui::Id::unique("new_practice")).show(ctx, |ui| {
            ui.heading("Practice tournament");
            egui::Grid::new("np")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Model");
                    combo(ui, "np_model", &mut f.model, &models);
                    ui.end_row();
                    ui.label("Players");
                    ui.add(egui::DragValue::new(&mut f.players).range(2..=9));
                    ui.end_row();
                    ui.label("Average stack");
                    ui.add(egui::DragValue::new(&mut f.avg).range(5..=60).suffix(" bb"));
                    ui.end_row();
                    ui.label("Hands");
                    ui.add(egui::DragValue::new(&mut f.hands).range(1..=100_000));
                    ui.end_row();
                    ui.label("Pace");
                    ui.add(
                        egui::DragValue::new(&mut f.pace)
                            .range(0..=5000)
                            .speed(50)
                            .suffix(" ms a move"),
                    );
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut f.human, "Play a seat yourself (in the web app)");
                    ui.end_row();
                });
            ok_cancel(ui, &mut done);
        });
        match done {
            Some(true) => self.client.post(
                "/v1/practice",
                json!({"model": f.model, "players": f.players, "avg_bb": f.avg, "hands": f.hands,
                       "pace_ms": f.pace, "human": f.human}),
                Tag::NewPractice { human: f.human },
            ),
            Some(false) => {}
            None => self.new_practice = Some(f),
        }
    }

    // ---- Models ----

    fn models_page(&mut self, ui: &mut egui::Ui) {
        let p = self.pal();
        ui.horizontal(|ui| {
            if primary(ui, &p, "Install a model package…").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .set_title("Model package")
                    .add_filter("Model packages", &["gz"])
                    .set_directory(client::home_dir())
                    .pick_file()
                {
                    let f = f.to_string_lossy().into_owned();
                    if std::path::Path::new(&format!("{f}.sha256")).exists() {
                        self.yes(Then::Install(f));
                    } else {
                        self.ask(
                            "There is no .sha256 beside the package to check it against. Install anyway?",
                            Then::Install(f),
                        );
                    }
                }
            }
            if ui.button("Open the models folder").clicked() {
                mkdirs(&models_dir());
                let _ = open::that(models_dir());
            }
        });
        let h = ui.available_height();
        let w = ui.available_width();
        card_sized(ui, &p, "Models", Vec2::new(w, h * 0.62), |ui| {
            let rows: Vec<[String; 4]> = self
                .models
                .iter()
                .map(|m| {
                    [
                        string(m, "name"),
                        string(m, "game"),
                        int(m, "players", 0).to_string(),
                        string(m, "about"),
                    ]
                })
                .collect();
            grid_table(
                ui,
                "models_t",
                &["Model", "Game", "Players", "About"],
                &rows,
                None,
            );
        });
        card_sized(
            ui,
            &p,
            "Solvers",
            Vec2::new(w, ui.available_height()),
            |ui| {
                let rows: Vec<[String; 3]> = self
                    .solvers
                    .iter()
                    .map(|s| {
                        [
                            string(s, "name"),
                            if boolean(s, "available", false) {
                                "yes"
                            } else {
                                "no"
                            }
                            .into(),
                            string(s, "about"),
                        ]
                    })
                    .collect();
                grid_table(
                    ui,
                    "solvers_t",
                    &["Solver", "Available", "About"],
                    &rows,
                    None,
                );
            },
        );
    }

    // ---- Connectors ----

    fn connectors_page(&mut self, ui: &mut egui::Ui) {
        let p = self.pal();
        ui.horizontal(|ui| {
            if primary(ui, &p, "Add a connector file…").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .set_title("Connector")
                    .add_filter("Connectors", &["yaml", "yml", "json"])
                    .set_directory(client::home_dir())
                    .pick_file()
                {
                    let f = f.to_string_lossy().into_owned();
                    self.client
                        .run_kestreld(vec!["check".into(), f.clone()], Run::CheckThenAdd(f));
                }
            }
            if ui.button("Check the selected one").clicked() {
                if let Some(c) = self.conn_selected.and_then(|k| self.connectors.get(k)) {
                    self.client
                        .run_kestreld(vec!["check".into(), string(c, "path")], Run::Check);
                }
            }
            if ui.button("Open your connectors folder").clicked() {
                mkdirs(&connectors_dir());
                let _ = open::that(connectors_dir());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Reload").clicked() {
                    self.refresh_connectors();
                }
            });
        });
        let h = ui.available_height() - 60.0;
        card_sized(
            ui,
            &p,
            "Connectors",
            Vec2::new(ui.available_width(), h),
            |ui| {
                let rows: Vec<[String; 5]> = self
                    .connectors
                    .iter()
                    .map(|c| {
                        let hosts: Vec<&str> =
                            arr(c, "hosts").iter().filter_map(Value::as_str).collect();
                        [
                            string(c, "name"),
                            string(c, "codec"),
                            int(c, "players", 0).to_string(),
                            hosts.join(", "),
                            string(c, "path"),
                        ]
                    })
                    .collect();
                grid_table(
                    ui,
                    "conn_t",
                    &["Connector", "Codec", "Players", "Talks to", "File"],
                    &rows,
                    Some(&mut self.conn_selected),
                );
            },
        );
        ui.label(muted(
            &p,
            "A connector names everything it talks to and the KESTREL_* variables it reads; check a file before adding \
             it. Each one is described in docs/design.md (Connector files).",
        ));
    }

    // ---- Settings (admin): settings.json, applied by restarting the server ----

    fn load_settings(&mut self) {
        let s = read_settings();
        let g = |k: &str, d: i64| s.get(k).and_then(Value::as_i64).unwrap_or(d);
        let b = |k: &str, d: bool| s.get(k).and_then(Value::as_bool).unwrap_or(d);
        let t = |k: &str| s.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let links = std::mem::take(&mut self.settings.links);
        self.settings = Settings {
            port: g("port", 8790),
            ws_port: g("ws_port", 8791),
            lan: b("lan", true),
            resolve_iters: g("resolve_iters", 500),
            search_samples: g("search_samples", 1024),
            resolve_floor: b("resolve_floor", true),
            ts_threads: g("texassolver_threads", 8),
            ts_bin: t("texassolver_bin"),
            ts_res: t("texassolver_resources"),
            sessions_dir: t("sessions_dir"),
            db: t("db"),
            pack: t("pack"),
            default_model: s
                .get("default_model")
                .and_then(Value::as_str)
                .unwrap_or("nm51")
                .to_string(),
            links,
        };
        self.settings_note = format!(
            "Saved in {}. Changes apply when Kestrel restarts.",
            settings_path()
        );
        if self.client.online {
            self.client.get("/v1/network", Tag::Network);
        }
    }

    fn save_settings(&mut self, lan_confirmed: bool) {
        let f = &self.settings;
        let mut s: Map<String, Value> = read_settings(); // keys this page does not show are kept
        let old_lan = s.get("lan").and_then(Value::as_bool).unwrap_or(true);
        s.insert("port".into(), json!(f.port));
        s.insert("ws_port".into(), json!(f.ws_port));
        s.insert("lan".into(), json!(f.lan));
        s.insert("default_model".into(), json!(f.default_model));
        s.insert("resolve_iters".into(), json!(f.resolve_iters));
        s.insert("search_samples".into(), json!(f.search_samples));
        s.insert("resolve_floor".into(), json!(f.resolve_floor));
        s.insert("texassolver_threads".into(), json!(f.ts_threads));
        for (k, v) in [
            ("texassolver_bin", &f.ts_bin),
            ("texassolver_resources", &f.ts_res),
            ("sessions_dir", &f.sessions_dir),
            ("pack", &f.pack),
            ("db", &f.db),
        ] {
            if v.trim().is_empty() {
                s.remove(k);
            } else {
                s.insert(k.into(), json!(v.trim()));
            }
        }
        if f.lan && !old_lan && !lan_confirmed {
            return self.ask(
                "Other devices on your network will be able to reach Kestrel with the access link. Continue?",
                Then::SaveAfterLan,
            );
        }
        if let Err(e) = write_settings(&s) {
            return self.warn(format!("Could not save: {e}"));
        }
        self.log_line(format!("settings saved: {}", settings_path()));
        if self.client.online {
            let playing = self.playing();
            if playing > 0 {
                self.ask(
                    format!("{playing} table(s) are playing. Restarting stops them. Restart now?"),
                    Then::Restart,
                );
            } else {
                self.client.restart_server();
            }
        } else {
            self.client.port = self.settings.port as u16;
            self.client.ensure_server();
        }
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        let p = self.pal();
        let mut nine = names(&self.models, |m| int(m, "players", 0) == 9);
        if !nine.contains(&self.settings.default_model) {
            nine.insert(0, self.settings.default_model.clone());
        }
        let mut rotate = false;
        let (mut save, mut revert) = (false, false);
        egui::ScrollArea::vertical().id_salt("settings").show(ui, |ui| {
            let f = &mut self.settings;
            card(ui, &p, "Server and network", |ui| {
                egui::Grid::new("set_server").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                    ui.label("Port (web app and REST)");
                    ui.add(egui::DragValue::new(&mut f.port).range(1024..=65535));
                    ui.end_row();
                    ui.label("WebSocket port (0: off)");
                    ui.add(egui::DragValue::new(&mut f.ws_port).range(0..=65535));
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut f.lan, "Reach Kestrel from other devices on the network (they need the access link)");
                    ui.end_row();
                    ui.label("Access links");
                    ui.add(egui::Label::new(f.links.as_str()).selectable(true));
                    ui.end_row();
                    ui.label("");
                    rotate = ui.button("New access token").on_hover_text("Every device has to open the new link again").clicked();
                    ui.end_row();
                });
            });
            ui.add_space(14.0);
            card(ui, &p, "Play", |ui| {
                egui::Grid::new("set_play").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                    ui.label("Default 9-max model");
                    combo(ui, "set_model", &mut f.default_model, &nine);
                    ui.end_row();
                    ui.label("River re-solve iterations");
                    ui.add(egui::DragValue::new(&mut f.resolve_iters).range(50..=20000));
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut f.resolve_floor, "Defence floor on re-solved river spots").on_hover_text(
                        "On (recommended): facing a big river bet, a re-solved decision never folds a hand in the top \
                         P/(P+B) of its range (pot P, bet B). Off: the re-solve alone.",
                    );
                    ui.end_row();
                    ui.label("9-max search deals per decision");
                    ui.add(egui::DragValue::new(&mut f.search_samples).range(1024..=4096));
                    ui.end_row();
                    ui.label("TexasSolver program");
                    browse(ui, &mut f.ts_bin, false);
                    ui.end_row();
                    ui.label("TexasSolver resources");
                    browse(ui, &mut f.ts_res, true);
                    ui.end_row();
                    ui.label("TexasSolver threads");
                    ui.add(egui::DragValue::new(&mut f.ts_threads).range(1..=256));
                    ui.end_row();
                });
            });
            ui.add_space(14.0);
            card(ui, &p, "Folders", |ui| {
                egui::Grid::new("set_files").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                    ui.label("Sessions folder");
                    browse(ui, &mut f.sessions_dir, true);
                    ui.end_row();
                    ui.label("Database (kestrel.db)");
                    browse(ui, &mut f.db, false);
                    ui.end_row();
                    ui.label("Heads-up data pack");
                    browse(ui, &mut f.pack, true);
                    ui.end_row();
                });
            });
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                save = primary(ui, &p, "Save and restart Kestrel").clicked();
                revert = ui.button("Revert").clicked();
            });
            ui.label(muted(&p, self.settings_note.as_str()));
        });
        if rotate {
            self.ask(
                "Make a new access token? Devices on the network will need the new link.",
                Then::NewToken,
            );
        }
        if save {
            self.save_settings(false);
        }
        if revert {
            self.load_settings();
        }
    }

    // ---- Log ----

    fn log_page(&mut self, ui: &mut egui::Ui) {
        let p = self.pal();
        let h = ui.available_height();
        card_sized(
            ui,
            &p,
            "Kestrel's output",
            Vec2::new(ui.available_width(), h),
            |ui| {
                egui::ScrollArea::both()
                    .id_salt("log")
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(self.log.join("\n")).monospace().size(12.0),
                            )
                            .selectable(true),
                        );
                    });
            },
        );
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(d) = self.dialogs.first() else {
            return;
        };
        let p = self.pal();
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("kestrel_box")).show(ctx, |ui| {
            ui.set_max_width(520.0);
            let (icon, text) = match d {
                Dialog::Info(t) => (("i", p.accent), t),
                Dialog::Warn(t) => (("!", p.loss), t),
                Dialog::Ask(t, _) => (("?", p.muted), t),
            };
            ui.horizontal_top(|ui| {
                // the box's kind as a round badge (the toolkit's fonts have no icon symbols)
                let (r, _) = ui.allocate_exact_size(Vec2::splat(24.0), egui::Sense::hover());
                ui.painter().circle_filled(r.center(), 11.0, icon.1);
                ui.painter().text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    icon.0,
                    egui::FontId::proportional(15.0),
                    Color32::WHITE,
                );
                ui.add(egui::Label::new(text.as_str()).selectable(true));
            });
            ui.add_space(8.0);
            ui.with_layout(
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| match d {
                    Dialog::Ask(..) => {
                        if ui.button("No").clicked() {
                            answer = Some(false);
                        }
                        if ui.button("Yes").clicked() {
                            answer = Some(true);
                        }
                    }
                    _ => {
                        if ui.button("OK").clicked() {
                            answer = Some(false);
                        }
                    }
                },
            );
        });
        if let Some(yes) = answer {
            if let Dialog::Ask(_, then) = self.dialogs.remove(0) {
                if yes {
                    self.yes(then);
                }
            }
        }
    }

    /// the web app's keys: 1-9 a table, g the grid, n a new table, t the theme
    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input()
            || !self.dialogs.is_empty()
            || self.new_table.is_some()
            || self.new_practice.is_some()
        {
            return;
        }
        let pressed = |k: Key| ctx.input(|i| i.key_pressed(k) && i.modifiers.is_none());
        const NUMS: [Key; 9] = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
        ];
        // these change the Tables page, so they show it rather than act on it unseen
        for (k, key) in NUMS.iter().enumerate() {
            if pressed(*key) {
                if let Some(id) = self.tables.keys().nth(k) {
                    self.selected = Some(*id);
                    self.grid = false;
                    self.tab = Tab::Tables;
                }
            }
        }
        if pressed(Key::G) {
            self.grid = !self.grid;
            self.tab = Tab::Tables;
        }
        if pressed(Key::N) {
            self.open_new_table();
        }
        if pressed(Key::T) {
            self.toggle_theme(ctx);
        }
    }
}

fn combo(ui: &mut egui::Ui, id: &str, value: &mut String, items: &[String]) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(value.clone())
        .width(240.0)
        .show_ui(ui, |ui| {
            for it in items {
                ui.selectable_value(value, it.clone(), it);
            }
        });
}

fn ok_cancel(ui: &mut egui::Ui, done: &mut Option<bool>) {
    ui.add_space(8.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui.button("Cancel").clicked() {
            *done = Some(false);
        }
        if ui.button("OK").clicked() {
            *done = Some(true);
        }
    });
}

/// a path field with a Browse… button
fn browse(ui: &mut egui::Ui, value: &mut String, dir: bool) {
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(value)
                .hint_text("default")
                .desired_width(360.0),
        );
        if ui.button("Browse…").clicked() {
            let start = if value.is_empty() {
                client::home_dir()
            } else {
                value.clone()
            };
            let d = rfd::FileDialog::new().set_directory(&start);
            let picked = if dir {
                d.set_title("Folder").pick_folder()
            } else {
                d.set_title("Program").pick_file()
            };
            if let Some(p) = picked {
                *value = p.to_string_lossy().into_owned();
            }
        }
    });
}

/// a read-only table whose last column takes the rest; with `selected`, rows can be picked
fn grid_table<const N: usize>(
    ui: &mut egui::Ui,
    id: &str,
    head: &[&str; N],
    rows: &[[String; N]],
    mut selected: Option<&mut Option<usize>>,
) {
    // every column but the last as wide as its widest text, measured before the table is laid out
    let font = egui::TextStyle::Body.resolve(ui.style());
    let width = |ui: &egui::Ui, text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE)
            .size()
            .x
    };
    let widths: Vec<f32> = (0..N - 1)
        .map(|j| {
            rows.iter()
                .map(|r| width(ui, &r[j]))
                .fold(width(ui, head[j]), f32::max)
                + 16.0
        })
        .collect();
    let mut t = TableBuilder::new(ui)
        .id_salt(id)
        .striped(true)
        .sense(egui::Sense::click());
    for w in widths {
        t = t.column(Column::exact(w));
    }
    t.column(Column::remainder())
        .header(22.0, |mut row| {
            for h in head {
                row.col(|ui| {
                    ui.strong(*h);
                });
            }
        })
        .body(|body| {
            body.rows(20.0, rows.len(), |mut row| {
                let k = row.index();
                if let Some(s) = selected.as_deref() {
                    row.set_selected(*s == Some(k));
                }
                for (j, c) in rows[k].iter().enumerate() {
                    row.col(|ui| {
                        // the columns fit their contents; the last takes the rest and cuts what does not fit
                        if j + 1 == N {
                            ui.add(egui::Label::new(c.as_str()).truncate());
                        } else {
                            ui.label(c.as_str());
                        }
                    });
                }
                if row.response().clicked() {
                    if let Some(s) = selected.as_deref_mut() {
                        *s = Some(k);
                    }
                }
            });
        });
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.client.tick();
        self.drain();
        if !self.tried_start && self.started_at.elapsed() >= std::time::Duration::from_millis(600) {
            self.tried_start = true;
            if !self.client.online {
                self.client.ensure_server(); // no server yet: start one
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let p = self.pal();
        self.keys(&ctx);
        egui::Panel::top("header")
            .frame(
                egui::Frame::new()
                    .fill(p.panel)
                    .inner_margin(egui::Margin::symmetric(18, 10)),
            )
            .show(ui, |ui| self.header(ui));
        egui::Panel::top("tabs")
            .frame(
                egui::Frame::new()
                    .fill(p.panel)
                    .inner_margin(egui::Margin::symmetric(18, 4)),
            )
            .show(ui, |ui| self.tabs(ui));
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg)
                    .inner_margin(egui::Margin::symmetric(20, 18)),
            )
            .show(ui, |ui| match self.tab {
                Tab::Tables => self.tables_page(ui),
                Tab::Review => self.review.ui(ui, &self.client, &p, self.dark),
                Tab::Spot => self.spot.ui(ui, &self.client, &p, self.dark),
                Tab::Trainer => self.trainer.ui(ui, &self.client, &p, self.dark),
                Tab::Opponents => self.opponents.ui(ui, &self.client, &p),
                Tab::Results => self.results.ui(ui, &self.client, &p),
                Tab::Models => self.models_page(ui),
                Tab::Connectors => self.connectors_page(ui),
                Tab::Settings => self.settings_page(ui),
                Tab::Log => self.log_page(ui),
            });
        self.new_table_dialog(&ctx);
        self.new_practice_dialog(&ctx);
        self.dialogs(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "dark", &self.dark);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.client.stop_owned(); // a server this app started stops with it
    }
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    let tab = args
        .iter()
        .position(|a| a == "--tab")
        .and_then(|k| args.get(k + 1))
        .cloned();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Kestrel")
        .with_inner_size([1280.0, 820.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(LOGO) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "kestrel",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, tab)))),
    )
}
