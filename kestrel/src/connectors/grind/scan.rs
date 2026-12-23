//! Bounded, single-pass lobby scan for the selection dry-run.
//!
//! `scan_lobby` drives the connector's `list` and `scroll` ops to read the
//! first few pages of the lobby into `GameCandidate`s; `parse_lobby_rows` is
//! the pure row→candidate step. The scan is a single pass under an action
//! budget — it never loops the lobby hunting for a better game.

use crate::connectors::connector::{Transport, Vars};
use crate::core::game_select::candidate::{Format, GameCandidate};
use serde_json::{json, Value};

/// How far a single scan pass may go.
pub struct LobbyCfg {
    pub rows_per_page: u32,
    pub max_pages: u32,
    pub action_budget: u32,
}

/// An explicit `kind`/`format`/`type` column value → a format, matched EXACTLY
/// (trimmed, case-insensitive) — never a substring. An unrecognised value is
/// `None`: the caller then skips the row, it does NOT fall through to a name
/// guess. (Classification is a money-safety boundary: the wrong format prices an
/// entry with the wrong EV model and buy-in assumptions.)
fn format_from_tag(s: &str) -> Option<Format> {
    match s.trim().to_ascii_lowercase().as_str() {
        "spin" | "spins" | "spin & go" | "spin&go" | "spingo" | "jackpot" | "windfall" => {
            Some(Format::Spin)
        }
        "mtt" | "mtts" | "tournament" | "tournaments" | "tourney" | "multi-table" => {
            Some(Format::Mtt)
        }
        "sng" | "sngs" | "sit & go" | "sit and go" | "sit-and-go" | "sit n go" | "sitngo" => {
            Some(Format::Sng)
        }
        "cash" | "ring" | "cash game" => Some(Format::Cash),
        _ => None,
    }
}

/// Infer a format from the game NAME by WHOLE-WORD keyword match (not
/// substring, so "cash" never matches inside "cashback"). A name that matches
/// exactly one format classifies; one that matches NONE, or MORE than one
/// (ambiguous), is `None` — fail-closed, never a precedence guess.
fn format_from_name(name: &str) -> Option<Format> {
    let words: std::collections::HashSet<String> = name
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let has = |k: &str| words.contains(k);
    let mut hits: Vec<Format> = Vec::new();
    if has("spin") || has("spins") || has("spingo") || has("jackpot") || has("windfall") {
        hits.push(Format::Spin);
    }
    if has("mtt") || has("mtts") || has("tournament") || has("tournaments") || has("tourney") {
        hits.push(Format::Mtt);
    }
    // sit-and-go: an explicit sng token, or the "sit … go" pair (word-level).
    if has("sng") || has("sngs") || has("sitngo") || (has("sit") && has("go")) {
        hits.push(Format::Sng);
    }
    if has("cash") || has("ring") {
        hits.push(Format::Cash);
    }
    match hits.as_slice() {
        [one] => Some(*one),
        _ => None, // 0 (unknown) or >1 (ambiguous) → fail-closed
    }
}

/// Classify a lobby row into a game format (kind), conservatively and
/// fail-closed:
/// 1. an explicit `kind`/`format`/`type` column is AUTHORITATIVE — matched
///    exactly, and if unrecognised/malformed it returns `None` (no fall-through
///    to a name guess);
/// 2. otherwise the game name is matched by whole word, and only a single
///    unambiguous match classifies.
///
/// Returns `None` whenever the format cannot be determined with confidence; the
/// caller skips the row (the director would have no model for an unknown format
/// anyway, and a misclassification is a money-safety hazard).
pub fn classify_row(row: &Value) -> Option<Format> {
    // 1) an explicit kind/format/type column wins and is authoritative. A
    // present (non-null) value classifies by EXACT match; an unknown or
    // malformed (non-string) value is None — never fall through to the name.
    for key in ["kind", "format", "type"] {
        match row.get(key) {
            Some(v) if v.is_null() => continue, // present-but-null = unspecified
            Some(v) => return v.as_str().and_then(format_from_tag),
            None => continue,
        }
    }
    // 2) otherwise infer from the game name's whole-word keywords.
    row.get("name")
        .and_then(Value::as_str)
        .and_then(format_from_name)
}

/// Normalise a lobby row's SNG economics into the `extra` keys [`SngEv`] reads:
/// `payouts` (a clean numeric prize ladder), `seats`, `fee_frac` and `speed`.
/// The whole row is kept (as for every format) and the canonical keys are merged
/// in; a column that is absent or malformed is simply NOT synthesised, so a row
/// without a readable ladder leaves `payouts` absent and `SngEv` fail-closes
/// (prices the −fee seed, Skips). The lobby `buyin` column is the TOTAL entry
/// cost (buy-in + fee) per the selection design, so a separately listed `fee` is
/// the fraction `fee/buyin` of it.
///
/// [`SngEv`]: crate::core::game_select::edge::SngEv
fn sng_economics(row: &Value) -> Value {
    let mut extra = match row {
        Value::Object(m) => m.clone(),
        _ => serde_json::Map::new(),
    };
    // seats: the explicit `seats` column, else the `field` entrant count.
    if let Some(s) = row
        .get("seats")
        .or_else(|| row.get("field"))
        .and_then(Value::as_u64)
    {
        extra.insert("seats".into(), json!(s));
    }
    // fee as a fraction of the total buy-in: an explicit `fee_frac` wins; else
    // derive `fee/buyin` (both finite, 0 ≤ fee < buyin). Anything else is left
    // absent ⇒ SngEv treats it as a 0 seed (fail-closed, Skip).
    let fee_frac = row
        .get("fee_frac")
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite() && (0.0..1.0).contains(f))
        .or_else(|| {
            let fee = row.get("fee").and_then(Value::as_f64)?;
            let buyin = row.get("buyin").and_then(Value::as_f64)?;
            (fee.is_finite() && buyin.is_finite() && buyin > 0.0 && (0.0..buyin).contains(&fee))
                .then_some(fee / buyin)
        });
    if let Some(f) = fee_frac {
        extra.insert("fee_frac".into(), json!(f));
    }
    // a clean prize ladder: a non-empty array of finite, non-negative numbers.
    // A single bad entry drops the whole ladder (fail-closed), matching
    // `SngEv::payouts_from`, so a garbled ladder never prices a game.
    if let Some(arr) = row.get("payouts").and_then(Value::as_array) {
        let clean: Option<Vec<f64>> = arr
            .iter()
            .map(|v| v.as_f64().filter(|x| x.is_finite() && *x >= 0.0))
            .collect();
        match clean {
            Some(c) if !c.is_empty() => {
                extra.insert("payouts".into(), json!(c));
            }
            // malformed/empty: drop any original so nothing garbled is carried.
            _ => {
                extra.remove("payouts");
            }
        }
    }
    Value::Object(extra)
}

/// Map a `list` op's `{rows:[{name,buyin,field,...}]}` to candidates, each
/// classified to its game format (spin / MTT / SNG / cash) so tournaments are
/// enumerated alongside spins. A row whose buy-in is missing/unreadable (null)
/// is skipped — money-safe, a game we cannot price is not a candidate; a row we
/// cannot classify is also skipped (fail-closed). The whole row is kept in
/// `extra`, so a format's EV model (e.g. a tournament's fee / prize pool /
/// late-reg / field) reads what it needs without a schema change here.
pub fn parse_lobby_rows(raw: &Value) -> Vec<GameCandidate> {
    let mut out = Vec::new();
    let rows = match raw.get("rows").and_then(Value::as_array) {
        Some(r) => r,
        None => return out,
    };
    for row in rows {
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        // buy-in is required and must be a readable number; skip the row otherwise (money-safe).
        let buyin = match row.get("buyin").and_then(Value::as_f64) {
            Some(b) => b,
            None => continue,
        };
        // classify the format; an unclassifiable row is not a candidate (fail-closed).
        let format = match classify_row(row) {
            Some(f) => f,
            None => continue,
        };
        // `read_cell` emits the OCR'd field as json!(f64) ⇒ a float number, so accept a float as
        // well as an integer; `as_u64` alone would read every live frame's field as 0.
        let field = row
            .get("field")
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
            .unwrap_or(0) as u32;
        // enrich `extra` with per-format economics the EV model reads; other
        // formats keep the whole row unchanged (no schema change here).
        let extra = match format {
            Format::Sng => sng_economics(row),
            _ => row.clone(),
        };
        out.push(GameCandidate {
            format,
            name,
            buyin,
            field,
            speed: row.get("speed").and_then(Value::as_str).map(str::to_string),
            extra,
        });
    }
    out
}

/// One bounded single pass: `list`, then up to `max_pages-1` `scroll`+`list`,
/// de-duplicating by game name, stopping at `max_pages`, when the action budget
/// is spent, or when a page adds nothing new.
pub fn scan_lobby(t: &mut dyn Transport, cfg: &LobbyCfg) -> Result<Vec<GameCandidate>, String> {
    let vars = Vars::new();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut actions: u32 = 0;
    for page in 0..cfg.max_pages {
        if actions >= cfg.action_budget {
            break;
        }
        let listed = t
            .call(&json!({"op": "list"}), &vars)
            .map_err(|e| e.to_string())?;
        actions += 1;
        let mut new_on_page = 0;
        for c in parse_lobby_rows(&listed) {
            if seen.insert(c.name.clone()) {
                out.push(c);
                new_on_page += 1;
            }
        }
        // end the pass early once a page (after the first) adds nothing new.
        if page > 0 && new_on_page == 0 {
            break;
        }
        // scroll to the next page unless this was the last allowed page or the budget is spent.
        if page + 1 < cfg.max_pages && actions < cfg.action_budget {
            t.call(
                &json!({"op": "scroll", "dir": "down", "amount": cfg.rows_per_page as i64}),
                &vars,
            )
            .map_err(|e| e.to_string())?;
            actions += 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::connector::CallError;

    struct FakeLobby {
        lists: u32,
        scrolls: u32,
    }
    impl FakeLobby {
        fn returning_same_row() -> Self {
            FakeLobby {
                lists: 0,
                scrolls: 0,
            }
        }
        fn list_calls(&self) -> u32 {
            self.lists
        }
        fn scroll_calls(&self) -> u32 {
            self.scrolls
        }
    }
    impl Transport for FakeLobby {
        fn call(&mut self, route: &Value, _vars: &Vars) -> Result<Value, CallError> {
            match route.get("op").and_then(Value::as_str).unwrap_or("") {
                "list" => {
                    self.lists += 1;
                    Ok(json!({"rows":[{"name":"spin-5","buyin":5.0,"field":3}]}))
                }
                "scroll" => {
                    self.scrolls += 1;
                    Ok(json!({"ok": true}))
                }
                other => Err(CallError::Other(format!("unexpected op {other}"))),
            }
        }
    }

    #[test]
    fn parse_skips_unreadable_rows() {
        let raw = json!({"rows":[
            {"name":"spin-5","buyin":5.0,"field":3},
            {"name":"spin-?","buyin":null,"field":3}   // unreadable buyin → skipped
        ]});
        let got = parse_lobby_rows(&raw);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "spin-5");
    }

    #[test]
    fn classify_covers_spin_mtt_sng_cash_and_unknown() {
        assert_eq!(
            classify_row(&json!({"name":"Spin & Go $5"})),
            Some(Format::Spin)
        );
        assert_eq!(
            classify_row(&json!({"name":"$1 Jackpot"})),
            Some(Format::Spin)
        );
        assert_eq!(
            classify_row(&json!({"name":"Daily Deepstack MTT"})),
            Some(Format::Mtt)
        );
        assert_eq!(
            classify_row(&json!({"name":"Hyper Sit & Go"})),
            Some(Format::Sng)
        );
        assert_eq!(
            classify_row(&json!({"name":"NLHE Cash 6-max"})),
            Some(Format::Cash)
        );
        // an explicit kind column overrides a misleading name.
        assert_eq!(
            classify_row(&json!({"name":"The Big One","kind":"mtt"})),
            Some(Format::Mtt)
        );
        // an unclassifiable row is None (fail-closed → not enumerated).
        assert_eq!(classify_row(&json!({"name":"Mystery Game 7"})), None);
    }

    #[test]
    fn classify_unrecognized_explicit_column_is_none_not_name_inferred() {
        // the name says "spin" but an explicit kind we don't recognise is
        // authoritative and fail-closed: None, NOT Spin (no fall-through).
        assert_eq!(
            classify_row(&json!({"name":"Spin & Go","kind":"omaha"})),
            None
        );
        assert_eq!(
            classify_row(&json!({"name":"Daily MTT","format":"roulette"})),
            None
        );
        // a malformed (non-string) explicit column is also None (never guessed).
        assert_eq!(classify_row(&json!({"name":"Daily MTT","kind":123})), None);
    }

    #[test]
    fn classify_null_explicit_column_falls_through_to_name() {
        // a present-but-null column means "unspecified" → name inference applies.
        assert_eq!(
            classify_row(&json!({"name":"Spin & Go","kind":null})),
            Some(Format::Spin)
        );
    }

    #[test]
    fn classify_ambiguous_name_is_none() {
        // a name carrying two formats' keywords is rejected, not resolved by a
        // silent precedence (spin + tournament here).
        assert_eq!(
            classify_row(&json!({"name":"Spin & Go Satellite to the Main Tournament"})),
            None
        );
    }

    #[test]
    fn classify_name_matches_whole_words_only() {
        // "cash" inside "cashback" is NOT a cash-game match (word boundary).
        assert_eq!(classify_row(&json!({"name":"Cashback Freeroll"})), None);
        // but a standalone "cash" word is.
        assert_eq!(
            classify_row(&json!({"name":"6-max Cash"})),
            Some(Format::Cash)
        );
    }

    #[test]
    fn parse_enumerates_tournaments_alongside_spins() {
        let raw = json!({"rows":[
            {"name":"Spin & Go","buyin":0.25,"field":3},
            {"name":"Daily MTT","buyin":1.0,"field":500,"speed":"turbo"},
            {"name":"Hyper SNG","buyin":0.50,"field":6},
            {"name":"NLHE Cash","buyin":0.10},        // cash: classified but unpriced downstream
            {"name":"Mystery 7","buyin":0.25}          // unknown → skipped (fail-closed)
        ]});
        let got = parse_lobby_rows(&raw);
        let kinds: Vec<_> = got.iter().map(|c| (c.name.as_str(), c.format)).collect();
        assert_eq!(
            kinds,
            vec![
                ("Spin & Go", Format::Spin),
                ("Daily MTT", Format::Mtt),
                ("Hyper SNG", Format::Sng),
                ("NLHE Cash", Format::Cash),
            ]
        );
    }

    #[test]
    fn parse_sng_row_carries_ladder_and_fee() {
        // an SNG row with a prize ladder, entrant count (as `field`) and a `fee`
        // ⇒ the candidate's extra carries the normalised SngEv keys (payouts,
        // seats, fee_frac). `buyin` is the total entry cost, so fee_frac=fee/buyin.
        let raw = json!({"rows":[
            {"name":"Hyper SNG","kind":"sng","buyin":1.0,"field":6,"fee":0.09,
             "payouts":[2.73,1.638,1.092],"speed":"hyper"},
            {"name":"Mystery SNG","kind":"sng","buyin":1.0,"field":6}  // no ladder
        ]});
        let got = parse_lobby_rows(&raw);
        assert_eq!(got.len(), 2);

        let a = &got[0];
        assert_eq!(a.format, Format::Sng);
        assert_eq!(
            a.extra["payouts"].as_array().unwrap().len(),
            3,
            "ladder carried into extra"
        );
        assert_eq!(a.extra["payouts"][0].as_f64().unwrap(), 2.73);
        assert_eq!(a.extra["seats"].as_u64().unwrap(), 6); // derived from `field`
        assert!(
            (a.extra["fee_frac"].as_f64().unwrap() - 0.09).abs() < 1e-9,
            "fee_frac = fee/buyin"
        );

        // a ladderless SNG stays classified Sng but carries NO payouts ⇒ SngEv
        // fail-closes downstream (never a priced guess).
        let b = &got[1];
        assert_eq!(b.format, Format::Sng);
        assert!(b.extra.get("payouts").is_none(), "no synthesised ladder");
    }

    #[test]
    fn field_reads_a_float_cell() {
        // read_cell emits the OCR'd field as json!(f64) ⇒ e.g. 6.0, so the parser must accept a
        // float, not only an integer: as_u64 alone silently yields field = 0 on every live frame.
        let raw = json!({"rows":[
            {"name":"Hyper SNG","kind":"sng","buyin":1.0,"field":6.0,"fee":0.09,
             "payouts":[2.73,1.638,1.092],"speed":"hyper"}
        ]});
        let got = parse_lobby_rows(&raw);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].field, 6, "a float field cell must parse to 6, not 0");
    }

    #[test]
    fn scan_is_bounded_and_dedups() {
        // fake transport returns the same single row on every `list`; scroll is a no-op.
        let mut t = FakeLobby::returning_same_row();
        let cfg = LobbyCfg {
            rows_per_page: 1,
            max_pages: 5,
            action_budget: 100,
        };
        let got = scan_lobby(&mut t, &cfg).unwrap();
        assert_eq!(got.len(), 1); // de-duped across pages
        assert!(t.list_calls() <= 5); // never exceeds max_pages
        assert!(t.scroll_calls() <= 4);
    }
}
