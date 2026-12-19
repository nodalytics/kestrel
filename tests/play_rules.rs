//! Kestrel's play rules (play_rules.rs) on spots built by hand: purify, the three-way fold, the shove read and the
//! station read, the bluffer read; the pro's set; mined rules. As tools/play_rules_check.cpp, line for line.

mod common;

use common::Checks;
use kestrel::core::play_rules::*;
use kestrel::core::table::{Menu, Rules, Table, BB};

fn card(rank: i32, suit: i32) -> i32 {
    rank * 4 + suit
}

/// the 9-max tournament menu and rules every spot here is built on: 20bb each, a big-blind ante, no open limps
fn actor(t: &Table) -> usize {
    t.actor() as usize
}

fn setup() -> (Menu, Rules, Vec<i64>) {
    let menu = Menu::named("mtt").expect("the mtt menu");
    let mut rules = Rules::new();
    rules.ante_bb = 1.0;
    rules.open_limp = false;
    (menu, rules, vec![20 * BB; 9])
}

#[test]
fn purify() -> Result<(), String> {
    let mut c = Checks::new();
    let (menu, rules, stacks) = setup();
    {
        // purify: a 2% move is dropped and the rest renormalised
        let t = Table::new(&stacks, &menu, &rules)?;
        let mut p = vec![0.0f32; menu.a];
        p[0] = 0.02;
        p[2] = 0.98;
        apply_play_rules(&t, actor(&t), card(12, 0), card(10, 1), &mut p, false);
        c.check(
            p[0] == 0.0 && (p[2] - 1.0).abs() < 1e-6,
            "purify drops a 2% fold of AQo",
        );
    }
    c.finish();
    Ok(())
}

#[test]
fn three_way_fold() -> Result<(), String> {
    let mut c = Checks::new();
    let (menu, rules, stacks) = setup();
    {
        // the three-way fold: UTG raises, UTG+1 calls, MP holds KTo (not premium) and must fold; JJ is kept
        let mut t = Table::new(&stacks, &menu, &rules)?;
        t.step(2)?;
        t.step(1)?;
        let mut p = vec![0.0f32; menu.a];
        p[1] = 0.6;
        p[2] = 0.4;
        let mut q = p.clone();
        apply_play_rules(&t, actor(&t), card(11, 0), card(8, 1), &mut p, false);
        c.check(p[0] == 1.0, "three-way pot: KTo folds");
        apply_play_rules(&t, actor(&t), card(9, 0), card(9, 1), &mut q, false);
        c.check(
            q[0] == 0.0 && (q[1] - 0.6).abs() < 1e-6,
            "three-way pot: JJ keeps its move",
        );
    }
    c.finish();
    Ok(())
}

#[test]
fn shove_read() -> Result<(), String> {
    let mut c = Checks::new();
    let (menu, rules, stacks) = setup();
    {
        // the shove read: UTG moves all in, everyone folds to the big blind
        c.check(shove_rate(5, 10) < 0.0, "fewer than 15 hands: no read");
        let (pro, bot) = (shove_rate(21, 33), shove_rate(30, 171));
        println!("       21 shoves in 33 hands reads {pro:.3}; 30 in 171 reads {bot:.3}");
        c.check(
            shove_call_threshold(pro) == 0.55 && shove_call_threshold(bot) == 0.0,
            "the pro's test is read, a busy bot is not",
        );
        // the prior holds the read back: 90 in 100 reads 0.71 (call from 0.55, which takes 232 bb/100 of the 247)
        c.check(
            shove_call_threshold(shove_rate(90, 100)) == 0.55,
            "90 shoves in 100 hands: call from 0.55",
        );
        c.check(
            shove_call_threshold(shove_rate(190, 200)) == 0.50,
            "190 in 200: call from 0.50",
        );
        let mut t = Table::new(&stacks, &menu, &rules)?;
        t.step(menu.a - 1)?;
        while t.actor() != 1 {
            t.step(0)?;
        }
        let mut p = vec![0.0f32; menu.a];
        p[0] = 0.9;
        p[1] = 0.1;
        let (mut q, mut r) = (p.clone(), p.clone());
        c.check(
            apply_shove_read(&t, 1, 0.58, 0.40, &mut p) && p[1] == 1.0,
            "strength 0.58 against a 40% shover: call",
        );
        c.check(
            apply_shove_read(&t, 1, 0.50, 0.40, &mut q) && q[0] == 1.0,
            "strength 0.50 against a 40% shover: fold",
        );
        c.check(
            !apply_shove_read(&t, 1, 0.80, 0.10, &mut r) && r[0] == 0.9,
            "a 10% shover: the network's own move",
        );
    }
    c.finish();
    Ok(())
}

#[test]
fn station_read() -> Result<(), String> {
    let mut c = Checks::new();
    let (menu, rules, stacks) = setup();
    {
        // the station read: UTG raises, the big blind calls; on the flop the big blind acts first, UTG a station
        c.check(
            postflop_aggression(0, 20) < 0.0,
            "fewer than 30 postflop bets and calls: no read",
        );
        c.check(
            is_station(postflop_aggression(0, 40)) && !is_station(postflop_aggression(55, 45)),
            "40 calls and no bets reads a station; 55 bets in 100 does not",
        );
        let mut t = Table::new(&stacks, &menu, &rules)?;
        let utg = actor(&t);
        t.step(2)?;
        while t.street() == 0 {
            let a = if t.actor() == 1 { 1 } else { 0 };
            t.step(a)?;
        }
        c.check(t.actor() == 1, "the big blind acts first on the flop");
        let (mut station, none) = (vec![false; 9], vec![false; 9]);
        station[utg] = true;
        let mut p = vec![0.0f32; menu.a];
        p[1] = 0.7;
        p[2] = 0.3;
        let (mut q, mut r, mut z) = (p.clone(), p.clone(), p.clone());
        let (l, _) = t.legal();
        let big = (2..=menu.a - 2).rev().find(|&a| l[a]);
        c.check(
            apply_station_read(&t, 1, 0.70, &station, &mut p) && big.is_some_and(|b| p[b] == 1.0),
            "strength 0.70: the biggest bet",
        );
        c.check(
            apply_station_read(&t, 1, 0.30, &station, &mut q) && q[1] == 1.0 && q[2] == 0.0,
            "strength 0.30: no bluff",
        );
        c.check(
            !apply_station_read(&t, 1, 0.55, &station, &mut r) && r[2] == 0.3,
            "strength 0.55: the network's own move",
        );
        c.check(
            !apply_station_read(&t, 1, 0.70, &none, &mut z) && z[2] == 0.3,
            "no station in the hand: no change",
        );
    }
    c.finish();
    Ok(())
}

#[test]
fn bluffer_read() -> Result<(), String> {
    let mut c = Checks::new();
    let (menu, rules, stacks) = setup();
    {
        // the bluffer read: UTG raises, the big blind calls; on the flop the big blind checks and UTG bets
        c.check(
            open_bet_rate(10, 20) < 0.0,
            "fewer than 30 chances to bet first: no read",
        );
        c.check(
            is_bluffer(open_bet_rate(60, 100)) && !is_bluffer(open_bet_rate(35, 100)),
            "60 first bets in 100 reads a bluffer; 35 does not",
        );
        c.check(
            !is_bluffer(open_bet_rate(16, 30)) && is_bluffer(open_bet_rate(17, 30)),
            "after 30 chances: 16 first bets (shrunk to 0.468) is not enough, 17 (0.488) is",
        );
        let mut t = Table::new(&stacks, &menu, &rules)?;
        let utg = actor(&t);
        t.step(2)?;
        while t.street() == 0 {
            let a = if t.actor() == 1 { 1 } else { 0 };
            t.step(a)?;
        }
        t.step(1)?; // the big blind checks
        c.check(actor(&t) == utg, "UTG acts after the check");
        t.step(2)?; // and bets
        while t.actor() != 1 {
            t.step(0)?;
        }
        let (mut bluffer, none) = (vec![false; 9], vec![false; 9]);
        bluffer[utg] = true;
        let mut p = vec![0.0f32; menu.a];
        p[0] = 0.6;
        p[1] = 0.4;
        let (mut q, mut r) = (p.clone(), p.clone());
        c.check(
            apply_bluffer_read(&t, 1, 0.55, &bluffer, &mut p) && p[0] == 0.0 && p[1] == 1.0,
            "strength 0.55: call, not fold",
        );
        c.check(
            !apply_bluffer_read(&t, 1, 0.40, &bluffer, &mut q) && q[0] == 0.6,
            "strength 0.40: the network's own move",
        );
        c.check(
            !apply_bluffer_read(&t, 1, 0.55, &none, &mut r) && r[0] == 0.6,
            "not a bluffer's bet: no change",
        );
    }
    c.finish();
    Ok(())
}

#[test]
fn pro_set() -> Result<(), String> {
    let mut c = Checks::new();
    let (menu, rules, stacks) = setup();
    {
        // the pro's set (net.json "play_rules": "pro")
        let fold_to = |t: &mut Table, seat: i32| -> Result<(), String> {
            while t.actor() != seat {
                t.step(0)?;
            }
            Ok(())
        };
        {
            // bb_defend: UTG raises to 2bb, everyone folds; the big blind's fold goes to the call
            let mut t = Table::new(&stacks, &menu, &rules)?;
            t.step_to(2 * BB)?;
            fold_to(&mut t, 1)?;
            let mut p = vec![0.0f32; menu.a];
            p[0] = 0.7;
            p[1] = 0.3;
            apply_play_rules(&t, 1, card(5, 0), card(0, 1), &mut p, true);
            c.check(
                p[0] == 0.0 && p[1] == 1.0,
                "pro: the big blind defends 72o against a 2bb raise",
            );
        }
        {
            // mp_open: UTG first in with AQo never folds; 72o may
            let t = Table::new(&stacks, &menu, &rules)?;
            let mut p = vec![0.0f32; menu.a];
            p[0] = 0.6;
            p[2] = 0.4;
            let mut q = p.clone();
            apply_play_rules(&t, actor(&t), card(12, 0), card(10, 1), &mut p, true);
            c.check(p[0] == 0.0 && p[2] == 1.0, "pro: UTG opens AQo");
            apply_play_rules(&t, actor(&t), card(5, 0), card(0, 1), &mut q, true);
            c.check(q[0] == 0.6, "pro: UTG's 72o keeps its fold");
        }
        {
            // btn_steal: folded to the button, any two cards raise to the size nearest 2bb
            let mut t = Table::new(&stacks, &menu, &rules)?;
            fold_to(&mut t, 8)?;
            let (l, tg) = t.legal();
            let two = 2.0f32 * BB as f32;
            let mut want: Option<usize> = None;
            for k in 0..menu.s {
                if l[2 + k] && want.is_none_or(|w| (tg[k] - two).abs() < (tg[w] - two).abs()) {
                    want = Some(k);
                }
            }
            let mut p = vec![0.0f32; menu.a];
            p[0] = 1.0;
            apply_play_rules(&t, 8, card(5, 0), card(0, 1), &mut p, true);
            c.check(
                want.is_some_and(|w| p[2 + w] == 1.0),
                "pro: the button raises 72o to the size nearest 2bb",
            );
            let mut q = vec![0.0f32; menu.a];
            q[0] = 1.0;
            apply_play_rules(&t, 8, card(5, 0), card(0, 1), &mut q, false);
            c.check(q[0] == 1.0, "standard: the button's fold stands");
        }
        {
            // set_mine: UTG raises to 2.5bb; MP calls 66 with 20bb
            let mut t = Table::new(&stacks, &menu, &rules)?;
            t.step_to(5 * BB / 2)?;
            let mut p = vec![0.0f32; menu.a];
            p[0] = 0.5;
            p[menu.a - 1] = 0.5;
            apply_play_rules(&t, actor(&t), card(4, 0), card(4, 1), &mut p, true);
            c.check(p[1] == 1.0, "pro: 66 calls a 2.5bb raise");
        }
        {
            // bb_no_shove: UTG raises to 3bb, folded to the big blind: its all-in goes to the call
            let mut t = Table::new(&stacks, &menu, &rules)?;
            t.step_to(3 * BB)?;
            fold_to(&mut t, 1)?;
            let mut p = vec![0.0f32; menu.a];
            p[0] = 0.5;
            p[menu.a - 1] = 0.5;
            apply_play_rules(&t, 1, card(12, 0), card(12, 1), &mut p, true);
            c.check(
                p[0] == 0.5 && p[1] == 0.5 && p[menu.a - 1] == 0.0,
                "pro: the big blind calls AA instead of shoving",
            );
        }
        {
            // fold_3way_pro: UTG raises, UTG+1 calls; JJ folds in the pro's set, QQ does not
            let mut t = Table::new(&stacks, &menu, &rules)?;
            t.step(2)?;
            t.step(1)?;
            let mut p = vec![0.0f32; menu.a];
            p[1] = 0.6;
            p[2] = 0.4;
            let mut q = p.clone();
            apply_play_rules(&t, actor(&t), card(9, 0), card(9, 1), &mut p, true);
            c.check(p[0] == 1.0, "pro: three-way pot, JJ folds");
            apply_play_rules(&t, actor(&t), card(10, 0), card(10, 1), &mut q, true);
            c.check(
                q[0] == 0.0 && (q[1] - 0.6).abs() < 1e-6,
                "pro: three-way pot, QQ keeps its move",
            );
        }
    }
    c.finish();
    Ok(())
}

#[test]
fn mined_rules() -> Result<(), String> {
    let mut c = Checks::new();
    let (menu, rules, stacks) = setup();
    {
        // mined rules (research mined_rules.py): descriptors, parsing, only / never / mix
        let mut t = Table::new(&stacks, &menu, &rules)?;
        t.step(2)?; // UTG raises; UTG+1 to act with 72o
        let me = actor(&t);
        let x = mined_descriptors(&t, me, card(5, 0), card(0, 1), 0.30);
        c.check(
            x[0] == 0.0
                && x[1] == 0.0
                && x[9] == 1.0
                && x[15] == 5.0
                && x[16] == 0.0
                && x[17] == 0.0
                && x[18] == 0.0
                && x[19] == 5.0,
            "descriptors: preflop, not a blind, one raise, 72o",
        );
        c.check(
            x[4] > 0.0
                && x[10] == 9.0
                && x[11] == 1.0
                && x[12] == 0.0
                && (x[20] - 0.30).abs() < 1e-6,
            "descriptors: a raise to call, nine live, one other in, not first in, strength 0.30",
        );
        let sl = mined_slots(&t);
        c.check(
            sl[0] == Some(0)
                && sl[1] == Some(1)
                && sl[2].is_some_and(|s| s >= 2)
                && sl[3] >= sl[2]
                && sl[4] == Some(menu.a - 1),
            "slots: fold, call, raises, all in",
        );
        let text = r#"[
            {"id": "a", "when": [["street", "==", 0], ["strength", "<=", 0.45], ["to_call_bb", ">", 1.0]], "do": "call", "mode": "never"},
            {"id": "b", "when": [["street", ">", 0.5]], "do": "fold", "mode": "only"},
            {"id": "c", "when": [["pre_raises", "==", 1]], "do": "allin", "mode": "mix", "w": 0.5}]"#;
        let r = parse_mined_rules(&serde_json::from_str(text).map_err(|e| e.to_string())?)?;
        c.check(
            r.len() == 3 && r[0].mode == 1 && r[1].mv == 0 && r[2].mode == 2 && r[2].w == 0.5,
            "parse three rules",
        );
        let mut p = vec![0.0f32; menu.a];
        p[0] = 0.5;
        p[1] = 0.25;
        p[2] = 0.25;
        let n = apply_mined_rules(&t, me, card(5, 0), card(0, 1), 0.30, &r, &mut p);
        // a: the call's 0.25 spread over fold and the raise in proportion (2/3, 1/3); c: half of everything to all in
        c.check(
            n == 2
                && (p[0] - 1.0 / 3.0).abs() < 1e-6
                && p[1] == 0.0
                && (p[2] - 1.0 / 6.0).abs() < 1e-6
                && (p[menu.a - 1] - 0.5).abs() < 1e-6,
            "never call, then mix half to all in; the postflop rule does not match",
        );
        let bad = serde_json::from_str(
            r#"[{"when": [["moon", "<=", 1]], "do": "call", "mode": "only"}]"#,
        )
        .map_err(|e| e.to_string())?;
        c.check(
            parse_mined_rules(&bad).is_err(),
            "an unknown descriptor is refused",
        );
    }
    c.finish();
    Ok(())
}
