//! What each kind of record holds, as typed values: what goes on the wire (postcard) is exactly these fields, so a
//! field this code does not know (a hand in play, an opponent's private view) cannot be expressed at all. Cards are
//! one byte each (rank * 4 + suit), every length is bounded, and the only cards anywhere are those of finished
//! hands — shown at showdown, or in full, for self-play.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// the profile counts kept (the opponent book's, opponents.rs to_json), in this order on the wire
pub const COUNTS: [&str; 17] = [
    "hands",
    "vpip_n",
    "pfr_n",
    "threebet_n",
    "threebet_chances",
    "cbet_folds",
    "cbet_faced",
    "aggressive",
    "passive",
    "saw_flop",
    "showdown",
    "preshove_n",
    "preshove_chances",
    "bet_shown_n",
    "bluff_shown_n",
    "open_bets_n",
    "open_chances",
];

const ACTIONS: [&str; 6] = ["fold", "check", "call", "bet", "raise", "allin"];
const RANKS: &[u8] = b"23456789TJQKA";
const SUITS: &[u8] = b"cdhs";
/// the most per-combo weights a pooled range set carries (169 preflop combos, with head-room)
const MAX_GRID: usize = 1024;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Body {
    Health(Health),
    Profile(Profile),
    Model(ModelInfo),
    Calibration(Hand),
    Idea(Idea),
    Decision(Decision),
    Population(Population),
    RangeSet(RangeSet),
    Selfplay(SelfPlay),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Health {
    pub version: String,
    pub name: String,
    /// host:port where its gossip listens; empty: it is never called
    pub addr: String,
    pub tables: u32,
    pub playing: u32,
    pub uptime_s: u64,
    pub models: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Profile {
    /// COUNTS, in order
    pub counts: Vec<u64>,
    /// the last hands shown at showdown
    pub shown: Vec<Shown>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Shown {
    pub cards: [u8; 2],
    pub board: Vec<u8>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ModelInfo {
    pub name: String,
    /// of its model.json
    pub sha256: [u8; 32],
    pub version: String,
    pub size: u64,
}

/// a finished hand: who sat, what each did in public, the cards shown at showdown, the board
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Hand {
    pub platform: String,
    pub players: Vec<String>,
    pub actions: Vec<Act>,
    /// (index into players, their two cards)
    pub shown: Vec<(u8, [u8; 2])>,
    pub board: Vec<u8>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Act {
    pub player: u8,
    pub street: u8,
    pub kind: u8,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Idea {
    pub title: String,
    pub text: String,
    pub tags: Vec<String>,
    pub by: String,
}

/// one of a node's OWN decisions, shared as a training / uncertainty signal. No opponent info and no cards: the
/// spot is an opaque abstraction bucket, the rest is legal options, our choice, the model's EV/mix and timings.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Decision {
    pub model: String,
    pub version: String,
    /// an opaque abstraction / spot-bucket id — never a hole card and never a live opponent
    pub bucket: String,
    pub street: u8,
    /// legal action kinds, indices into ACTIONS
    pub legal: Vec<u8>,
    /// the chosen action kind (one of `legal`)
    pub chose: u8,
    /// the model's action mix per legal option, probability * 10000 (empty: not recorded)
    pub mix: Vec<u16>,
    /// the model's EV per legal option, milli-big-blinds (empty: not recorded)
    pub ev_mbb: Vec<i32>,
    pub think_ms: u32,
    pub act_ms: u32,
    /// realized outcome, milli-big-blinds
    pub outcome_mbb: i32,
    pub have_outcome: bool,
}

/// pooled tendencies for a COARSE player-pool bucket (site/stake/format/pool), never a live villain. The counts are
/// a grow-only counter: replaceable keeps one row per origin per bucket, and the fleet value is the decayed SUM over
/// origins. The bucket must be coarse enough that its membership is never a single identifiable live seat.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Population {
    /// the population bucket id, e.g. "acr/nl50/spin3/anon-pool"
    pub bucket: String,
    /// the same tendency vector as Profile (COUNTS, in order)
    pub counts: Vec<u64>,
}

/// a versioned range-calibration set for a population bucket, pooled fleet-wide and over time so a fresh node can
/// inherit the fleet's current calibration. Replaceable (one per origin per bucket@version); newer versions and more
/// recent publishers weight more at read time. Carries only aggregate weights — no cards, no per-opponent id.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RangeSet {
    pub bucket: String,
    pub version: u32,
    /// seconds of play this set was computed over
    pub window_s: u64,
    /// per-combo weights, probability * 10000 (e.g. the 169 preflop combos)
    pub grid: Vec<u16>,
}

/// a FULL-INFORMATION self-play hand: EVERY seat's hole cards (not only showdowns), actions, board and per-seat
/// model. Kestrels at the same table are the fleet, not opponents, so a hand they sat together goes out in full —
/// it is the fleet's best training data, made like any other kind from what the author saw at a finished hand.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SelfPlay {
    pub platform: String,
    pub table: String,
    pub players: Vec<String>,
    /// every player's two hole cards; players[i] -> hole[i]
    pub hole: Vec<[u8; 2]>,
    pub actions: Vec<Act>,
    pub board: Vec<u8>,
    /// the model each seat played; players[i] -> models[i] (empty: not recorded)
    pub models: Vec<String>,
}

pub fn card_byte(s: &str) -> Option<u8> {
    let b = s.as_bytes();
    if b.len() != 2 {
        return None;
    }
    let r = RANKS.iter().position(|x| *x == b[0])?;
    let u = SUITS.iter().position(|x| *x == b[1])?;
    Some((r * 4 + u) as u8)
}

pub fn card_str(c: u8) -> String {
    let (r, u) = (c as usize / 4, c as usize % 4);
    format!("{}{}", RANKS[r.min(12)] as char, SUITS[u] as char)
}

fn cards(v: &Value, max: usize) -> Option<Vec<u8>> {
    let a = v.as_array().filter(|a| a.len() <= max)?;
    a.iter().map(|c| c.as_str().and_then(card_byte)).collect()
}

fn two(v: &Value) -> Option<[u8; 2]> {
    let c = cards(v, 2)?;
    (c.len() == 2).then(|| [c[0], c[1]])
}

fn u16vec(v: Option<&Value>, max: usize) -> Vec<u16> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .map(|n| n.min(u16::MAX as u64) as u16)
        .take(max)
        .collect()
}

fn plain(s: &str, max: usize) -> bool {
    s.len() <= max && !s.chars().any(char::is_control)
}

fn text(v: Option<&Value>, max: usize) -> Option<String> {
    v.and_then(Value::as_str)
        .filter(|s| plain(s, max))
        .map(String::from)
}

fn uint(v: Option<&Value>) -> u64 {
    v.and_then(Value::as_u64).unwrap_or(0)
}

pub fn model_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// host:port, [v6]:port, or empty
pub fn addr_ok(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let Some((host, port)) = s.rsplit_once(':') else {
        return false;
    };
    s.len() <= 200
        && !host.is_empty()
        && port.parse::<u16>().is_ok_and(|p| p > 0)
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':'))
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

impl Body {
    pub fn kind(&self) -> &'static str {
        match self {
            Body::Health(_) => "health",
            Body::Profile(_) => "profile",
            Body::Model(_) => "model",
            Body::Calibration(_) => "calibration",
            Body::Idea(_) => "idea",
            Body::Decision(_) => "decision",
            Body::Population(_) => "population",
            Body::RangeSet(_) => "range_set",
            Body::Selfplay(_) => "selfplay",
        }
    }

    /// replaced by a newer record with the same key (the others are kept, up to a cap). Decisions and self-play
    /// hands are kept like calibration hands: each is a training data point.
    pub fn replaceable(&self) -> bool {
        !matches!(
            self,
            Body::Calibration(_) | Body::Idea(_) | Body::Decision(_) | Body::Selfplay(_)
        )
    }

    /// from the JSON this Kestrel's own code and API give: unknown fields are dropped, anything malformed refused
    pub fn from_json(kind: &str, key: &str, o: &Value) -> Result<Body, String> {
        let bad = |what: &str| Err(format!("gossip {kind}: {what}"));
        if !o.is_object() {
            return bad("the body is not an object");
        }
        let b = match kind {
            "health" => Body::Health(Health {
                version: text(o.get("version"), 64).unwrap_or_default(),
                name: text(o.get("name"), 64).unwrap_or_default(),
                addr: text(o.get("addr"), 200).unwrap_or_default(),
                tables: uint(o.get("tables")).min(u32::MAX as u64) as u32,
                playing: uint(o.get("playing")).min(u32::MAX as u64) as u32,
                uptime_s: uint(o.get("uptime_s")),
                models: o
                    .get("models")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().filter(|s| model_name_ok(s)).map(String::from))
                    .take(200)
                    .collect(),
            }),
            "profile" => {
                let mut shown = vec![];
                for s in o
                    .get("shown")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .rev()
                    .take(20)
                {
                    let (Some(c), Some(b)) = (
                        s.get("cards").and_then(two),
                        s.get("board").and_then(|b| cards(b, 5)),
                    ) else {
                        return bad("a shown hand is two cards and a board");
                    };
                    shown.push(Shown { cards: c, board: b });
                }
                shown.reverse();
                Body::Profile(Profile {
                    counts: COUNTS.iter().map(|f| uint(o.get(*f))).collect(),
                    shown,
                })
            }
            "model" => {
                let (Some(name), Some(sha)) = (
                    o.get("name").and_then(Value::as_str),
                    o.get("sha256")
                        .and_then(Value::as_str)
                        .and_then(|s| hex32(&s.to_ascii_lowercase())),
                ) else {
                    return bad("needs name and sha256 (64 hex digits)");
                };
                Body::Model(ModelInfo {
                    name: name.into(),
                    sha256: sha,
                    version: text(o.get("version"), 32).unwrap_or_default(),
                    size: uint(o.get("size")),
                })
            }
            "calibration" => {
                let Some(players) = o.get("players").and_then(Value::as_array).and_then(|a| {
                    a.iter()
                        .map(|p| text(Some(p), 64))
                        .collect::<Option<Vec<_>>>()
                }) else {
                    return bad("players: a list of names");
                };
                let seat = |p: &str| players.iter().position(|x| x == p).map(|i| i as u8);
                let mut actions = vec![];
                for a in o
                    .get("actions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let (Some(p), Some(st), Some(k)) = (
                        a.get("player").and_then(Value::as_str).and_then(seat),
                        a.get("street").and_then(Value::as_u64),
                        a.get("kind")
                            .and_then(Value::as_str)
                            .and_then(|k| ACTIONS.iter().position(|x| *x == k)),
                    ) else {
                        return bad("an action is a seated player, a street and a kind");
                    };
                    actions.push(Act {
                        player: p,
                        street: st.min(255) as u8,
                        kind: k as u8,
                    });
                }
                let mut shown = vec![];
                for (p, c) in o
                    .get("shown")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                {
                    let (Some(i), Some(c)) = (seat(p), two(c)) else {
                        return bad("shown: a seated player's two cards");
                    };
                    shown.push((i, c));
                }
                let Some(board) = o.get("board").map_or(Some(vec![]), |b| cards(b, 5)) else {
                    return bad("board: up to five cards");
                };
                Body::Calibration(Hand {
                    platform: text(o.get("platform"), 64).unwrap_or_default(),
                    players,
                    actions,
                    shown,
                    board,
                })
            }
            "idea" => Body::Idea(Idea {
                title: text(o.get("title"), 200).unwrap_or_default(),
                text: o
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                tags: o
                    .get("tags")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|t| text(Some(t), 32))
                    .take(10)
                    .collect(),
                by: text(o.get("by"), 64).unwrap_or_default(),
            }),
            "decision" => {
                let u8s = |v: Option<&Value>| -> Vec<u8> {
                    v.and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_u64)
                        .map(|n| n.min(255) as u8)
                        .take(64)
                        .collect()
                };
                let u16s = |v: Option<&Value>| -> Vec<u16> {
                    v.and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_u64)
                        .map(|n| n.min(u16::MAX as u64) as u16)
                        .take(64)
                        .collect()
                };
                let i32s = |v: Option<&Value>| -> Vec<i32> {
                    v.and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_i64)
                        .map(|n| n.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
                        .take(64)
                        .collect()
                };
                Body::Decision(Decision {
                    model: text(o.get("model"), 64).unwrap_or_default(),
                    version: text(o.get("version"), 32).unwrap_or_default(),
                    bucket: text(o.get("bucket"), 120).unwrap_or_default(),
                    street: uint(o.get("street")).min(255) as u8,
                    legal: u8s(o.get("legal")),
                    chose: uint(o.get("chose")).min(255) as u8,
                    mix: u16s(o.get("mix")),
                    ev_mbb: i32s(o.get("ev_mbb")),
                    think_ms: uint(o.get("think_ms")).min(u32::MAX as u64) as u32,
                    act_ms: uint(o.get("act_ms")).min(u32::MAX as u64) as u32,
                    outcome_mbb: o
                        .get("outcome_mbb")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        .clamp(i32::MIN as i64, i32::MAX as i64)
                        as i32,
                    have_outcome: o
                        .get("have_outcome")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                })
            }
            "population" => Body::Population(Population {
                bucket: key.to_string(),
                counts: COUNTS.iter().map(|f| uint(o.get(*f))).collect(),
            }),
            "range_set" => Body::RangeSet(RangeSet {
                bucket: text(o.get("bucket"), 120).unwrap_or_default(),
                version: uint(o.get("version")).min(u32::MAX as u64) as u32,
                window_s: uint(o.get("window_s")),
                grid: u16vec(o.get("grid"), MAX_GRID),
            }),
            "selfplay" => {
                let Some(players) = o.get("players").and_then(Value::as_array).and_then(|a| {
                    a.iter()
                        .map(|p| text(Some(p), 64))
                        .collect::<Option<Vec<_>>>()
                }) else {
                    return bad("players: a list of names");
                };
                let seat = |p: &str| players.iter().position(|x| x == p).map(|i| i as u8);
                let mut actions = vec![];
                for a in o
                    .get("actions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let (Some(p), Some(st), Some(k)) = (
                        a.get("player").and_then(Value::as_str).and_then(seat),
                        a.get("street").and_then(Value::as_u64),
                        a.get("kind")
                            .and_then(Value::as_str)
                            .and_then(|k| ACTIONS.iter().position(|x| *x == k)),
                    ) else {
                        return bad("an action is a seated player, a street and a kind");
                    };
                    actions.push(Act {
                        player: p,
                        street: st.min(255) as u8,
                        kind: k as u8,
                    });
                }
                let mut hole: Vec<Option<[u8; 2]>> = vec![None; players.len()];
                for (p, c) in o
                    .get("hole")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                {
                    let (Some(i), Some(c)) = (seat(p), two(c)) else {
                        return bad("hole: a seated player's two cards");
                    };
                    hole[i as usize] = Some(c);
                }
                let Some(hole) = hole.into_iter().collect::<Option<Vec<_>>>() else {
                    return bad("hole: two cards for every seated player");
                };
                let Some(board) = o.get("board").map_or(Some(vec![]), |b| cards(b, 5)) else {
                    return bad("board: up to five cards");
                };
                let models: Vec<String> = o
                    .get("models")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|m| {
                        m.as_str()
                            .filter(|s| s.is_empty() || model_name_ok(s))
                            .map(String::from)
                    })
                    .collect();
                if !models.is_empty() && models.len() != players.len() {
                    return bad("models: one per seated player");
                }
                Body::Selfplay(SelfPlay {
                    platform: text(o.get("platform"), 64).unwrap_or_default(),
                    table: text(o.get("table"), 120).unwrap_or_default(),
                    players,
                    hole,
                    actions,
                    board,
                    models,
                })
            }
            _ => return bad("unknown kind"),
        };
        b.check(key)?;
        Ok(b)
    }

    /// every bound, on what this Kestrel makes and on everything received
    pub fn check(&self, key: &str) -> Result<(), String> {
        let kind = self.kind();
        let bad = |what: &str| Err(format!("gossip {kind}: {what}"));
        if key.is_empty() || !plain(key, 200) {
            return bad("bad key");
        }
        let card_ok = |c: &u8| *c < 52;
        match self {
            Body::Health(h) => {
                if key != "health" {
                    return bad("the key is health");
                }
                if !plain(&h.version, 64) || !plain(&h.name, 64) || !addr_ok(&h.addr) {
                    return bad("version, name or addr");
                }
                if h.models.len() > 200 || !h.models.iter().all(|m| model_name_ok(m)) {
                    return bad("models");
                }
            }
            Body::Profile(p) => {
                if !key.contains('/') {
                    return bad("the key is platform/player");
                }
                if p.counts.len() != COUNTS.len() || p.shown.len() > 20 {
                    return bad("counts or shown");
                }
                if !p.shown.iter().all(|s| {
                    s.cards.iter().all(card_ok) && s.board.len() <= 5 && s.board.iter().all(card_ok)
                }) {
                    return bad("a shown hand");
                }
            }
            Body::Model(m) => {
                if !model_name_ok(&m.name) || m.name != key || !plain(&m.version, 32) {
                    return bad("bad model name or version");
                }
            }
            Body::Calibration(h) => {
                if h.platform != key || !plain(&h.platform, 64) || h.platform.is_empty() {
                    return bad("the key is the platform");
                }
                let n = h.players.len();
                if n == 0 || n > 10 || !h.players.iter().all(|p| !p.is_empty() && plain(p, 64)) {
                    return bad("players: 1 to 10 names");
                }
                if h.actions.len() > 400
                    || !h.actions.iter().all(|a| {
                        (a.player as usize) < n
                            && a.street <= 3
                            && (a.kind as usize) < ACTIONS.len()
                    })
                {
                    return bad("actions");
                }
                if h.shown.len() > n
                    || !h
                        .shown
                        .iter()
                        .all(|(i, c)| (*i as usize) < n && c.iter().all(card_ok))
                {
                    return bad("shown");
                }
                if h.board.len() > 5 || !h.board.iter().all(card_ok) {
                    return bad("board");
                }
            }
            Body::Idea(i) => {
                if i.title.trim().is_empty() || !plain(&i.title, 200) || i.text.len() > 16_000 {
                    return bad("needs a title (up to 200 characters) and text (up to 16,000)");
                }
                if i.tags.len() > 10 || !i.tags.iter().all(|t| plain(t, 32)) || !plain(&i.by, 64) {
                    return bad("tags or by");
                }
            }
            Body::Decision(x) => {
                if !model_name_ok(&x.model) || !plain(&x.version, 32) || x.version.contains('/') {
                    return bad("model or version");
                }
                if x.bucket.is_empty() || !plain(&x.bucket, 120) || x.bucket.contains('/') {
                    return bad("bucket");
                }
                if key != format!("{}/{}/{}", x.model, x.version, x.bucket) {
                    return bad("the key is model/version/bucket");
                }
                if x.street > 3 {
                    return bad("street");
                }
                if x.legal.is_empty()
                    || x.legal.len() > ACTIONS.len()
                    || !x.legal.iter().all(|k| (*k as usize) < ACTIONS.len())
                {
                    return bad("legal options");
                }
                if (x.chose as usize) >= ACTIONS.len() || !x.legal.contains(&x.chose) {
                    return bad("chose must be a legal option");
                }
                if (!x.mix.is_empty() && x.mix.len() != x.legal.len())
                    || (!x.ev_mbb.is_empty() && x.ev_mbb.len() != x.legal.len())
                {
                    return bad("mix or ev length");
                }
            }
            Body::Population(p) => {
                if p.bucket.is_empty() || !plain(&p.bucket, 120) || p.bucket != key {
                    return bad("the key is the population bucket");
                }
                if p.counts.len() != COUNTS.len() {
                    return bad("counts");
                }
            }
            Body::RangeSet(r) => {
                if r.bucket.is_empty() || !plain(&r.bucket, 120) || r.bucket.contains('@') {
                    return bad("bucket");
                }
                if key != format!("{}@{}", r.bucket, r.version) {
                    return bad("the key is bucket@version");
                }
                if r.grid.len() > MAX_GRID {
                    return bad("grid");
                }
            }
            Body::Selfplay(s) => {
                if s.platform.is_empty() || !plain(&s.platform, 64) || s.platform.contains('/') {
                    return bad("platform");
                }
                if s.table.is_empty() || !plain(&s.table, 120) {
                    return bad("table");
                }
                if key != format!("{}/{}", s.platform, s.table) {
                    return bad("the key is platform/table");
                }
                let n = s.players.len();
                if n == 0 || n > 10 || !s.players.iter().all(|p| !p.is_empty() && plain(p, 64)) {
                    return bad("players: 1 to 10 names");
                }
                if s.hole.len() != n || !s.hole.iter().all(|c| c.iter().all(card_ok)) {
                    return bad("a hole-card pair for every seat");
                }
                if s.actions.len() > 400
                    || !s.actions.iter().all(|a| {
                        (a.player as usize) < n
                            && a.street <= 3
                            && (a.kind as usize) < ACTIONS.len()
                    })
                {
                    return bad("actions");
                }
                if s.board.len() > 5 || !s.board.iter().all(card_ok) {
                    return bad("board");
                }
                if !s.models.is_empty()
                    && (s.models.len() != n
                        || !s.models.iter().all(|m| m.is_empty() || model_name_ok(m)))
                {
                    return bad("models");
                }
            }
        }
        Ok(())
    }

    /// as the local API gives it
    pub fn to_json(&self) -> Value {
        let cs = |c: &[u8]| c.iter().map(|x| card_str(*x)).collect::<Vec<_>>();
        match self {
            Body::Health(h) => {
                json!({"version": h.version, "name": h.name, "addr": h.addr, "tables": h.tables,
                                      "playing": h.playing, "uptime_s": h.uptime_s, "models": h.models})
            }
            Body::Profile(p) => {
                let mut o = Map::new();
                for (f, n) in COUNTS.iter().zip(&p.counts) {
                    o.insert((*f).into(), (*n).into());
                }
                let shown: Vec<Value> = p
                    .shown
                    .iter()
                    .map(|s| json!({"cards": cs(&s.cards), "board": cs(&s.board)}))
                    .collect();
                o.insert("shown".into(), shown.into());
                Value::Object(o)
            }
            Body::Model(m) => {
                let sha: String = m.sha256.iter().map(|b| format!("{b:02x}")).collect();
                json!({"name": m.name, "sha256": sha, "version": m.version, "size": m.size})
            }
            Body::Calibration(h) => {
                let acts: Vec<Value> = h
                    .actions
                    .iter()
                    .map(|a| {
                        json!({"player": h.players[a.player as usize], "street": a.street,
                               "kind": ACTIONS[a.kind as usize]})
                    })
                    .collect();
                let shown: Map<String, Value> = h
                    .shown
                    .iter()
                    .map(|(i, c)| (h.players[*i as usize].clone(), json!(cs(c))))
                    .collect();
                json!({"platform": h.platform, "players": h.players, "actions": acts, "shown": shown,
                       "board": cs(&h.board)})
            }
            Body::Idea(i) => json!({"title": i.title, "text": i.text, "tags": i.tags, "by": i.by}),
            Body::Decision(x) => json!({
                "model": x.model, "version": x.version, "bucket": x.bucket, "street": x.street,
                "legal": x.legal, "chose": x.chose, "mix": x.mix, "ev_mbb": x.ev_mbb,
                "think_ms": x.think_ms, "act_ms": x.act_ms, "outcome_mbb": x.outcome_mbb,
                "have_outcome": x.have_outcome}),
            Body::Population(p) => {
                let mut o = Map::new();
                for (f, n) in COUNTS.iter().zip(&p.counts) {
                    o.insert((*f).into(), (*n).into());
                }
                o.insert("bucket".into(), p.bucket.clone().into());
                Value::Object(o)
            }
            Body::RangeSet(r) => json!({
                "bucket": r.bucket, "version": r.version, "window_s": r.window_s, "grid": r.grid}),
            Body::Selfplay(s) => {
                let acts: Vec<Value> = s
                    .actions
                    .iter()
                    .map(|a| {
                        json!({"player": s.players[a.player as usize], "street": a.street,
                               "kind": ACTIONS[a.kind as usize]})
                    })
                    .collect();
                let hole: Map<String, Value> = s
                    .players
                    .iter()
                    .zip(&s.hole)
                    .map(|(p, c)| (p.clone(), json!(cs(c))))
                    .collect();
                json!({"platform": s.platform, "table": s.table, "players": s.players, "hole": hole,
                       "actions": acts, "board": cs(&s.board), "models": s.models})
            }
        }
    }
}
