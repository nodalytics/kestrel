//! Kestrel's 9-max search, as ctest ran kestrel_search_check (--spots 2 --repeats 4): the bounty scoring of an exact
//! move, the ESS floor, and common random numbers (the counterpart of research's ninemax_search_check.py).

mod common;

use common::{data, pack, s, Checks};
use kestrel::core::buckets::{bucket_of, buckets_init, river_board, river_bucket};
use kestrel::core::icm::{end_stacks, icm};
use kestrel::core::net::{end_equity, features, start_equity, strength, Net, TourneyCtx};
use kestrel::core::ninemax_search::{ninemax_search, OppDecision, SearchConfig};
use kestrel::core::ninemax_spot::{
    concede_action, ninemax_decide, NMAction, NMOption, NMPlayer, NMSpot,
};
use kestrel::core::random::{discrete, Mt64};
use kestrel::core::table::{Menu, Table, BB};

/// a heads-up pre-flop spot: the first player shoves, the hero (the other) to act; ctx: prizes and, with beta, bounties
struct Spot {
    t: Table,
    ctx: TourneyCtx,
    hist: Vec<OppDecision>,
    hero: usize,
}

fn shove_spot(net: &Net, beta: f64, s0: i64, s1: i64) -> Result<Spot, String> {
    let info = net.info();
    let mut stacks = vec![0i64; 9];
    stacks[0] = s0 * BB;
    stacks[1] = s1 * BB;
    let mut t = Table::new(&stacks, &Menu::named(&info.menu)?, &info.rules)?;
    let mut ctx = TourneyCtx {
        pay: vec![0.0; 9],
        ..Default::default()
    };
    ctx.pay[0] = 0.65 * (1.0 - beta);
    ctx.pay[1] = 0.35 * (1.0 - beta);
    if beta > 0.0 {
        ctx.bounty = vec![0.7 * beta, 0.3 * beta, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    }
    let st: Vec<f64> = stacks.iter().map(|&x| x as f64).collect();
    ctx.eq0 = start_equity(&st, &ctx)?;
    let a_n = t.menu().a;
    let i = t.actor() as usize;
    let (l, _) = t.legal();
    let hist = vec![OppDecision {
        seat: i,
        street: 0,
        slot: a_n - 1,
        feat: features(&t, info, Some(&ctx))?,
        legal: l,
    }];
    t.step(a_n - 1)?;
    let hero = t.actor() as usize;
    Ok(Spot { t, ctx, hist, hero })
}

fn part_bounty(c: &mut Checks, data: &str) -> Result<(), String> {
    println!("bounty");
    for (name, beta) in [("nm30", 0.5), ("nm25", 0.0)] {
        let net = Net::load(&format!("{data}/models/ninemax/{name}"))?;
        for (s0, s1) in [(12i64, 30i64), (30, 12), (20, 20)] {
            let sp = shove_spot(&net, beta, s0, s1)?;
            let cfg = SearchConfig {
                samples: 64,
                min_ess: 0.0,
                ..Default::default()
            };
            let r = ninemax_search(&net, &sp.t, &sp.ctx, &sp.hist, sp.hero, [0, 5], &[], &cfg)?;
            let mut f = sp.t.clone();
            f.step(0)?;
            let st0: Vec<f64> = sp.t.stack.iter().map(|&x| x as f64).collect();
            let chips: f64 = st0.iter().fold(0.0, |a, x| a + x);
            let ranks = vec![0i32; 9];
            let pay = f.payoffs(&ranks);
            let h = sp.hero;
            let want = (end_equity(&st0, &pay, &sp.ctx, &f.contrib, &f.folded, &ranks)?[h]
                - start_equity(&st0, &sp.ctx)?[h])
                * chips
                / BB as f64;
            let plain = (icm(&end_stacks(&st0, &pay), &sp.ctx.pay)?[h]
                - icm(&st0, &sp.ctx.pay)?[h])
                * chips
                / BB as f64;
            let w = format!(
                "{name} {s0}bb vs {s1}bb: Q(fold) {:.6}, the trainer's reward {want:.6} (plain ICM {plain:.6})",
                r.q[0]
            );
            c.check(f.done() && (r.q[0] - want).abs() < 1e-9, &w);
        }
    }
    Ok(())
}

/// post-flop spots of at most three players from self-play: the table at the hero's decision and what search needs
struct Live {
    t: Table,
    ctx: TourneyCtx,
    hist: Vec<OppDecision>,
    hero: usize,
    hole: [i32; 2],
    board: Vec<i32>,
}

fn spots(net: &Net, n: usize, seed: u64) -> Result<Vec<Live>, String> {
    let info = net.info();
    let mut rng = Mt64::new(seed);
    let mut out = vec![];
    let prizes = [0.30, 0.20, 0.145, 0.105, 0.08, 0.065, 0.05, 0.035, 0.02];
    while out.len() < n {
        let stacks: Vec<i64> = (0..9)
            .map(|_| BB * (8 + (rng.next_u64() % 40) as i64))
            .collect();
        let mut ctx = TourneyCtx {
            pay: prizes.to_vec(),
            ..Default::default()
        };
        ctx.eq0 = start_equity(&stacks.iter().map(|&x| x as f64).collect::<Vec<_>>(), &ctx)?;
        let mut deck: Vec<i32> = (0..52).collect();
        rng.shuffle(&mut deck);
        let bk: Vec<[i32; 4]> = (0..9)
            .map(|s| {
                let c = [
                    deck[2 * s],
                    deck[2 * s + 1],
                    deck[18],
                    deck[19],
                    deck[20],
                    deck[21],
                    deck[22],
                ];
                [
                    bucket_of(&c[..2]),
                    bucket_of(&c[..5]),
                    bucket_of(&c[..6]),
                    bucket_of(&c),
                ]
            })
            .collect();
        let mut t = Table::new(&stacks, &Menu::named(&info.menu)?, &info.rules)?;
        let hero = (rng.next_u64() % 9) as usize;
        let nb = [0usize, 3, 4, 5];
        let mut hist: Vec<OppDecision> = vec![];
        let mut taken = false;
        while !t.done() {
            let (i, st) = (t.actor() as usize, t.street());
            let (l, _) = t.legal();
            let f = features(&t, info, Some(&ctx))?;
            let live = (0..9).filter(|&s| t.seated[s] && !t.folded[s]).count();
            if i == hero && st >= 1 && live <= 3 && !taken {
                out.push(Live {
                    t: t.clone(),
                    ctx: ctx.clone(),
                    hist: hist.clone(),
                    hero,
                    hole: [deck[2 * hero], deck[2 * hero + 1]],
                    board: deck[18..18 + nb[st as usize]].to_vec(),
                });
                taken = true;
            }
            let mut lg = vec![];
            net.forward(
                &f,
                &bk[i],
                st,
                strength(info, st, bk[i][st as usize]),
                &mut lg,
                None,
            );
            let p = net.policy(&lg, &l);
            let act = discrete(&p, &mut rng);
            if i != hero {
                hist.push(OppDecision {
                    seat: i,
                    street: st,
                    slot: act,
                    feat: f,
                    legal: l,
                });
            }
            t.step(act)?;
        }
    }
    Ok(out)
}

fn part_ess_crn(c: &mut Checks, data: &str, nspots: usize, repeats: usize) -> Result<(), String> {
    let net = Net::load(&format!("{data}/models/ninemax/nm25"))?;
    let info = net.info();
    let sp = spots(&net, nspots, 11)?;
    println!("ess");
    let (mut fell, mut n) = (0, 0);
    for s in &sp {
        let mut cfg = SearchConfig {
            samples: 64,
            ..Default::default()
        };
        for floor in [0.0, 1.01] {
            cfg.min_ess = floor;
            let r = ninemax_search(&net, &s.t, &s.ctx, &s.hist, s.hero, s.hole, &s.board, &cfg)?;
            let st = s.t.street();
            let nb = [0usize, 3, 4, 5];
            let mut cards = vec![s.hole[0], s.hole[1]];
            cards.extend_from_slice(&s.board);
            let mut bk = [0i32; 4];
            for k in 0..=st as usize {
                bk[k] = bucket_of(&cards[..2 + nb[k]]);
            }
            let mut lg = vec![];
            let f = features(&s.t, info, Some(&s.ctx))?;
            net.forward(
                &f,
                &bk,
                st,
                strength(info, st, bk[st as usize]),
                &mut lg,
                None,
            );
            let p = net.policy(&lg, &s.t.legal().0);
            let (mut gap, mut ones) = (0.0f64, 0);
            for a in 0..p.len() {
                gap = gap.max((r.policy[a] - p[a]).abs() as f64);
                ones += i32::from(r.policy[a] == 1.0);
            }
            let ok = if floor > 1.0 {
                r.fell_back && gap < 1e-5
            } else {
                !r.fell_back && ones == 1
            };
            fell += i32::from(ok);
            n += 1;
        }
        let d = SearchConfig {
            samples: 256,
            ..Default::default()
        };
        let r = ninemax_search(&net, &s.t, &s.ctx, &s.hist, s.hero, s.hole, &s.board, &d)?;
        println!(
            "    spot ess {:.1} of 256: {}",
            r.ess,
            if r.fell_back {
                "below the floor, the network's policy"
            } else {
                "searched"
            }
        );
    }
    c.check(
        fell == n,
        &format!("floor 1.01: the network's policy (fell_back); floor 0: one greedy move ({fell} of {n})"),
    );

    println!("crn");
    let mut v: [Vec<f64>; 2] = [vec![], vec![]];
    for s in &sp {
        for (crn, vc) in v.iter_mut().enumerate() {
            let mut q: Vec<Vec<f64>> = vec![];
            for k in 0..repeats {
                // the same deals every time (seed), new rollout draws (rollout_seed)
                let cfg = SearchConfig {
                    samples: 256,
                    min_ess: 0.0,
                    crn: crn == 1,
                    seed: 7,
                    rollout_seed: 1000 + k as u64,
                    ..Default::default()
                };
                q.push(
                    ninemax_search(&net, &s.t, &s.ctx, &s.hist, s.hero, s.hole, &s.board, &cfg)?.q,
                );
            }
            for a in 0..q[0].len() {
                for b in a + 1..q[0].len() {
                    if q[0][a].is_nan() || q[0][b].is_nan() {
                        continue;
                    }
                    let (mut m, mut m2) = (0.0, 0.0);
                    for x in &q {
                        m += x[a] - x[b];
                        m2 += (x[a] - x[b]) * (x[a] - x[b]);
                    }
                    let r = repeats as f64;
                    m /= r;
                    vc.push((m2 / r - m * m) * r / (r - 1.0));
                }
            }
        }
    }
    let mean = |x: &[f64]| x.iter().fold(0.0, |a, y| a + y) / x.len() as f64;
    let lr: Vec<f64> = (0..v[0].len())
        .map(|k| (v[1][k].max(1e-12) / v[0][k].max(1e-12)).ln())
        .collect();
    println!(
        "  {nspots} spots x {repeats} searches, 256 samples, {} move pairs, same deals: var of Q(a) - Q(b) independent \
         {:.4}, crn {:.4} bb^2 (ratio of means {:.3}, per-pair geometric mean {:.3})",
        v[0].len(),
        mean(&v[0]),
        mean(&v[1]),
        mean(&v[1]) / mean(&v[0]),
        mean(&lr).exp()
    );
    Ok(())
}

/// buckets are process-wide and loaded once, so both tests may ask for them
fn setup() -> String {
    buckets_init(&pack()).expect("the pack's buckets");
    s(&data())
}

#[test]
fn search_bounty() {
    let data = setup();
    let mut c = Checks::new();
    part_bounty(&mut c, &data).expect("search");
    c.finish();
}

#[test]
fn search_ess_and_crn() {
    let data = setup();
    let mut c = Checks::new();
    part_ess_crn(&mut c, &data, 2, 4).expect("search");
    c.finish();
}

/// the search ranks a river board's holdings once and looks each seat up: the same bucket as bucket_of, every time
#[test]
fn river_buckets_by_board_are_bucket_of() {
    setup();
    let mut rng = Mt64::new(20261220);
    let mut deck: Vec<i32> = (0..52).collect();
    let mut checked = 0;
    for _ in 0..60 {
        rng.shuffle(&mut deck);
        let board = [deck[0], deck[1], deck[2], deck[3], deck[4]];
        let Some(rb) = river_board(&board) else {
            return; // a pack with river buckets: bucket_of is a lookup already
        };
        for k in 0..20 {
            let (a, b) = (deck[5 + 2 * k], deck[6 + 2 * k]);
            let cards = [a, b, board[0], board[1], board[2], board[3], board[4]];
            assert_eq!(river_bucket(&rb, [a, b]), bucket_of(&cards), "{cards:?}");
            checked += 1;
        }
        assert_eq!(
            river_bucket(&rb, [board[0], deck[5]]),
            -1,
            "a card on the board"
        );
        assert_eq!(
            river_bucket(&rb, [deck[5], deck[5]]),
            -1,
            "the same card twice"
        );
    }
    assert_eq!(checked, 1200);
}

/// in play: a co-seated Kestrel's hand is published to the fleet and pinned exactly — the search deals it to
/// that seat in every deal, stops reading the seat, and the hero's call tracks the pinned hand
fn part_inplay(c: &mut Checks, data: &str) -> Result<(), String> {
    println!("inplay");
    let net = Net::load(&format!("{data}/models/ninemax/nm25"))?;
    let pin = |seat: usize, cards: [i32; 2]| {
        let mut m = std::collections::BTreeMap::new();
        m.insert(seat, cards);
        m
    };
    for (s0, s1) in [(30i64, 30i64), (12i64, 30i64)] {
        let sp = shove_spot(&net, 0.0, s0, s1)?;
        let opp = sp.hist[0].seat;
        let cfg = |known: std::collections::BTreeMap<usize, [i32; 2]>| SearchConfig {
            samples: 256,
            min_ess: 0.0,
            known,
            ..Default::default()
        };
        let free = ninemax_search(
            &net,
            &sp.t,
            &sp.ctx,
            &sp.hist,
            sp.hero,
            [0, 5],
            &[],
            &cfg(std::collections::BTreeMap::new()),
        )?;
        // As Ah = 12*4+3, 12*4+2; 7s 2h = 5*4+3, 0*4+2
        let aa = ninemax_search(
            &net,
            &sp.t,
            &sp.ctx,
            &sp.hist,
            sp.hero,
            [0, 5],
            &[],
            &cfg(pin(opp, [51, 50])),
        )?;
        let low = ninemax_search(
            &net,
            &sp.t,
            &sp.ctx,
            &sp.hist,
            sp.hero,
            [0, 5],
            &[],
            &cfg(pin(opp, [23, 2])),
        )?;
        c.check(
            aa.ess == 256.0 && low.ess == 256.0,
            &format!(
                "{s0}bb vs {s1}bb: a pinned seat is not read, its moves carry no weight (ess {}/256)",
                aa.ess
            ),
        );
        c.check(
            aa.q[1] < low.q[1],
            &format!(
                "{s0}bb vs {s1}bb: calling into a pinned AA is worth {:.4} bb, into a pinned 72o {:.4} bb",
                aa.q[1],
                low.q[1]
            ),
        );
        c.check(
            (aa.q[1] - free.q[1]).abs() > 1e-3,
            &format!(
                "{s0}bb vs {s1}bb: pinning the opponent to AA moves the call from {:.4} to {:.4} bb",
                free.q[1],
                aa.q[1]
            ),
        );
        for (why, seat) in [("the hero", sp.hero), ("an empty seat", 3usize)] {
            let e = ninemax_search(
                &net,
                &sp.t,
                &sp.ctx,
                &sp.hist,
                sp.hero,
                [0, 5],
                &[],
                &cfg(pin(seat, [51, 50])),
            );
            c.check(
                matches!(&e, Err(x) if x.contains("a known hand is not a seated opponent")),
                &format!("{s0}bb vs {s1}bb: pinning {why} is refused: {e:?}"),
            );
        }
    }
    Ok(())
}

#[test]
fn search_inplay() {
    let data = setup();
    let mut c = Checks::new();
    part_inplay(&mut c, &data).expect("search");
    c.finish();
}

/// a published hand that names nobody at the table is refused, not dealt
#[test]
fn a_known_hand_that_is_not_seated_is_refused() {
    let data = setup();
    let net = Net::load(&format!("{data}/models/ninemax/nm25")).expect("nm25");
    let sp = NMSpot {
        players: vec![
            NMPlayer {
                id: "A".into(),
                stack: 3000.0,
                bounty: 0.0,
            },
            NMPlayer {
                id: "B".into(),
                stack: 3000.0,
                bounty: 0.0,
            },
            NMPlayer {
                id: "C".into(),
                stack: 3000.0,
                bounty: 0.0,
            },
        ],
        button: "B".into(),
        me: "A".into(),
        sb: 25.0,
        bb: 50.0,
        hole: ["8s".into(), "Ks".into()],
        actions: vec![
            NMAction {
                player: "B".into(),
                street: 0,
                kind: "check".into(),
                to: 0.0,
                add: -1.0,
                left: -1.0,
            },
            NMAction {
                player: "C".into(),
                street: 0,
                kind: "call".into(),
                to: 50.0,
                add: -1.0,
                left: -1.0,
            },
        ],
        known: {
            let mut m = std::collections::BTreeMap::new();
            m.insert("D".to_string(), ["Ah".to_string(), "Kd".to_string()]);
            m
        },
        ..Default::default()
    };
    let cfg = SearchConfig {
        samples: 64,
        min_ess: 0.0,
        ..Default::default()
    };
    let adv = ninemax_decide(&net, &sp, Some(&cfg)).expect("decide");
    assert!(
        adv.error
            .contains("a known hand for D is not a seated opponent"),
        "the spot was not refused: {:?}",
        adv.error
    );
}

/// the simple co-seat model: a hand strictly behind a pinned co-seat's commits no more chips —
/// check if free, fold facing a bet; a hand ahead (or tied, or unpinned) is left to the menu.
/// Preflop the comparison is the network's own preflop strength.
fn part_concede(c: &mut Checks, data: &str) -> Result<(), String> {
    println!("concede");
    let net = Net::load(&format!("{data}/models/ninemax/nm25"))?;
    let opt = |action: &str| NMOption {
        action: action.into(),
        to: 0.0,
        add: 0.0,
        prob: 1.0,
        slot: 0,
        label: action.into(),
        q: f64::NAN,
    };
    // heads-up: A on the button (the big blind) checks, B (the hero) faces 25; the pinned co-seat
    // is always A
    let spot = |hole: [&str; 2], board: &[&str], peer: Option<[&str; 2]>| -> NMSpot {
        let mut known = std::collections::BTreeMap::new();
        if let Some(p) = peer {
            known.insert("A".to_string(), [p[0].to_string(), p[1].to_string()]);
        }
        NMSpot {
            players: vec![
                NMPlayer {
                    id: "A".into(),
                    stack: 3000.0,
                    bounty: 0.0,
                },
                NMPlayer {
                    id: "B".into(),
                    stack: 3000.0,
                    bounty: 0.0,
                },
            ],
            button: "A".into(),
            me: "B".into(),
            sb: 25.0,
            bb: 50.0,
            hole: [hole[0].to_string(), hole[1].to_string()],
            board: board.iter().map(|s| s.to_string()).collect(),
            actions: vec![NMAction {
                player: "A".into(),
                street: 0,
                kind: "check".into(),
                to: 0.0,
                add: -1.0,
                left: -1.0,
            }],
            known,
            ..Default::default()
        }
    };
    // postflop, behind (K high vs pocket aces): the free check is taken, a bet is folded to
    let sp = spot(["8s", "Ks"], &["Tc", "Jd", "Qh"], Some(["Ac", "Ad"]));
    c.check(
        concede_action(&net, &sp, &[opt("check"), opt("call"), opt("raise")])
            == Some("check".into()),
        "behind postflop with a free check: it is taken",
    );
    c.check(
        concede_action(&net, &sp, &[opt("fold"), opt("call")]) == Some("fold".into()),
        "behind postflop facing a bet: it is folded",
    );
    // ahead (A K high vs 8 7 high): the menu decides
    let sp = spot(["Ac", "Kc"], &["2d", "3h", "9s"], Some(["8c", "7d"]));
    c.check(
        concede_action(&net, &sp, &[opt("check"), opt("bet")]).is_none(),
        "ahead postflop: no forced action",
    );
    // tied (both just the board, on the river): no forced action
    let sp = spot(
        ["2s", "3h"],
        &["Ac", "Kd", "Qh", "Js", "Ts"],
        Some(["4c", "5d"]),
    );
    c.check(
        concede_action(&net, &sp, &[opt("check"), opt("bet")]).is_none(),
        "tied on the board: no forced action",
    );
    // preflop, behind (32o vs AA, by the network's own strength): check, never put in chips
    let sp = spot(["3d", "2h"], &[], Some(["Ac", "Ad"]));
    c.check(
        concede_action(&net, &sp, &[opt("check"), opt("call"), opt("raise")])
            == Some("check".into()),
        "preflop 32o behind AA: the free check is taken",
    );
    // preflop, ahead (AKs vs 32o): the menu decides
    let sp = spot(["As", "Ks"], &[], Some(["3d", "2h"]));
    c.check(
        concede_action(&net, &sp, &[opt("bet"), opt("raise")]).is_none(),
        "preflop ahead: no forced action",
    );
    // no pinned hand: nothing to concede to
    let sp = spot(["8s", "Ks"], &["Tc", "Jd", "Qh"], None);
    c.check(
        concede_action(&net, &sp, &[opt("check"), opt("call")]).is_none(),
        "no pinned hand: no forced action",
    );
    // neither check nor fold is legal: the menu decides
    let sp = spot(["8s", "Ks"], &["Tc", "Jd", "Qh"], Some(["Ac", "Ad"]));
    c.check(
        concede_action(&net, &sp, &[opt("call")]).is_none(),
        "neither check nor fold legal: the menu decides",
    );
    Ok(())
}

#[test]
fn search_concede() {
    let data = setup();
    let mut c = Checks::new();
    part_concede(&mut c, &data).expect("concede");
    c.finish();
}

/// what session.rs does with a pinned hand by default (unless --collude concede is set): the
/// decision goes through the search, which deals the pinned hand to its seat in every deal — the
/// pinned seat is not read (ess is the full samples), and the per-action values move with the
/// pinned cards
fn part_pinned_routes_to_search(c: &mut Checks, data: &str) -> Result<(), String> {
    println!("pinned routes to search");
    let net = Net::load(&format!("{data}/models/ninemax/nm25"))?;
    // heads-up: A on the button (the big blind) checks, B (the hero) faces 25; A is the only
    // opponent, so pinning A pins every unknown card at the table
    let spot = |peer: [&str; 2]| NMSpot {
        players: vec![
            NMPlayer {
                id: "A".into(),
                stack: 3000.0,
                bounty: 0.0,
            },
            NMPlayer {
                id: "B".into(),
                stack: 3000.0,
                bounty: 0.0,
            },
        ],
        button: "A".into(),
        me: "B".into(),
        sb: 25.0,
        bb: 50.0,
        hole: ["8s".into(), "Ks".into()],
        actions: vec![NMAction {
            player: "A".into(),
            street: 0,
            kind: "check".into(),
            to: 0.0,
            add: -1.0,
            left: -1.0,
        }],
        known: {
            let mut m = std::collections::BTreeMap::new();
            m.insert("A".to_string(), [peer[0].to_string(), peer[1].to_string()]);
            m
        },
        ..Default::default()
    };
    let cfg = SearchConfig {
        samples: 256,
        min_ess: 0.0,
        ..Default::default()
    };
    for (peer, why) in [(["Ah", "Ad"] as [&str; 2], "AA"), (["7s", "2h"], "72o")] {
        let adv = ninemax_decide(&net, &spot(peer), Some(&cfg))?;
        c.check(
            adv.error.is_empty(),
            &format!("pinned {why}: the spot decided, not refused: {}", adv.error),
        );
        c.check(
            adv.searched,
            &format!("pinned {why}: the decision was searched"),
        );
        c.check(
            adv.ess == 256.0,
            &format!(
                "pinned {why}: the pinned seat is not read (ess {}/256)",
                adv.ess
            ),
        );
    }
    let aa = ninemax_decide(&net, &spot(["Ah", "Ad"]), Some(&cfg))?;
    let low = ninemax_decide(&net, &spot(["7s", "2h"]), Some(&cfg))?;
    let moved = aa
        .options
        .iter()
        .zip(low.options.iter())
        .any(|(x, y)| x.q.is_finite() && y.q.is_finite() && (x.q - y.q).abs() > 1e-3);
    c.check(
        moved,
        "pinning AA vs 72o moves the searched per-action values",
    );
    Ok(())
}

#[test]
fn pinned_routes_to_search() {
    let data = setup();
    let mut c = Checks::new();
    part_pinned_routes_to_search(&mut c, &data).expect("pinned routes to search");
    c.finish();
}
