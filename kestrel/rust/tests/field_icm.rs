//! ICM over a multi-table tournament's field (icm.rs field_icm), against a brute-force draw of the whole field's
//! finishing order, and how well the table's own ICM on the derived payouts stands in for it. As
//! tools/field_icm_check.cpp, with libstdc++'s draws (random.rs), so every number but the timings is the C++'s.

mod common;

use std::time::Instant;

use common::Checks;
use kestrel::core::icm::{field_icm, icm, FieldIcm};
use kestrel::core::random::{lognormal, std_sort, Mt64, Normal};

/// every player's expected prize: draw each player's exponential time with rate its stack, sort, pay the ladder
fn brute(all: &[f64], ladder: &[f64], sims: usize) -> Vec<f64> {
    let mut rng = Mt64::new(7);
    let n = all.len();
    let (mut eq, mut t) = (vec![0.0; n], vec![0.0; n]);
    for _ in 0..sims {
        for i in 0..n {
            t[i] = rng.exponential() / all[i];
        }
        let mut ord: Vec<usize> = (0..n).collect();
        std_sort(&mut ord, |&a, &b| t[a] < t[b]);
        for k in 0..n.min(ladder.len()) {
            eq[ord[k]] += ladder[k];
        }
    }
    eq.iter().map(|x| x / sims as f64).collect()
}

/// the table's ICM on the derived payouts, put back in the ladder's money: what the networks are shown
fn table_view(table: &[f64], f: &FieldIcm) -> Result<Vec<f64>, String> {
    Ok(icm(table, &f.pay)?
        .iter()
        .map(|x| x * f.table_scale + f.table_floor)
        .collect())
}

/// a top-heavy ladder, shares of 1
fn ladder_of(paid: usize) -> Vec<f64> {
    let l: Vec<f64> = (0..paid).map(|k| (k as f64 + 1.0).powf(-0.9)).collect();
    let s: f64 = l.iter().fold(0.0, |a, x| a + x);
    l.iter().map(|x| x / s).collect()
}

fn others_of(seed: u64, n: usize, avg: f64) -> Vec<f64> {
    let mut rng = Mt64::new(seed);
    let mut z = Normal::default();
    (0..n)
        .map(|_| lognormal(&mut z, &mut rng, avg.ln(), 0.6).round())
        .collect()
}

const TABLE: [f64; 9] = [
    1200.0, 3400.0, 800.0, 2500.0, 6100.0, 1900.0, 4200.0, 2900.0, 1500.0,
];

fn gap(a: &[f64], b: &[f64]) -> f64 {
    (0..9).fold(0.0f64, |d, i| d.max((a[i] - b[i]).abs()))
}

#[test]
fn final_table() -> Result<(), String> {
    let mut c = Checks::new();
    let table = TABLE;
    {
        // a final table: no one else, so the field is the table and its payouts are the ladder's
        let ladder = ladder_of(9);
        let f = field_icm(&table, &[], &ladder, 20000, 1)?;
        let e = icm(&table, &ladder)?;
        c.check(
            gap(&f.field, &e) < 1e-12,
            "a final table: field ICM is the table's ICM",
        );
        let v = table_view(&table, &f)?;
        c.check(
            gap(&v, &e) < 1e-12,
            "a final table: the derived payouts give the same equities",
        );
    }
    c.finish();
    Ok(())
}

#[test]
fn small_field_against_brute_force() -> Result<(), String> {
    let mut c = Checks::new();
    let table = TABLE;
    {
        // 36 players, 6 paid: field_icm (others one to a bin) against the brute force
        let others = others_of(3, 27, 2500.0);
        let ladder = ladder_of(6);
        let f = field_icm(&table, &others, &ladder, 200000, 1)?;
        let all: Vec<f64> = table.iter().chain(others.iter()).copied().collect();
        let b = brute(&all, &ladder, 400000);
        let d = gap(&f.field, &b);
        println!("       36 players, 6 paid: the largest gap to the brute force {d:.5} (prizes sum to 1)");
        c.check(
            d < 0.002,
            "field ICM agrees with the brute force (36 players, 6 paid)",
        );
    }
    c.finish();
    Ok(())
}

#[test]
fn binned_field_against_brute_force() -> Result<(), String> {
    let mut c = Checks::new();
    let table = TABLE;
    {
        // 300 players, 45 paid: the others in bins of about 9 (the normal and Poisson draws), against the brute force
        let others = others_of(5, 291, 2500.0);
        let ladder = ladder_of(45);
        let f = field_icm(&table, &others, &ladder, 100000, 1)?;
        let all: Vec<f64> = table.iter().chain(others.iter()).copied().collect();
        let b = brute(&all, &ladder, 100000);
        let (mut d, mut lo, mut hi) = (0.0f64, 1e9f64, -1e9f64);
        for i in 0..9 {
            d = d.max((f.field[i] - b[i]).abs());
            lo = lo.min(b[i]);
            hi = hi.max(b[i]);
        }
        println!(
            "       300 players, 45 paid: the largest gap to the brute force {d:.5}, {:.1}% of the table's spread",
            100.0 * d / (hi - lo)
        );
        c.check(
            d < 0.05 * (hi - lo),
            "field ICM agrees with the brute force (300 players, binned)",
        );
    }
    c.finish();
    Ok(())
}

#[test]
fn table_view_of_the_field() -> Result<(), String> {
    let mut c = Checks::new();
    let table = TABLE;
    println!("       the table's ICM on the derived payouts against ICM over the field (in the ladder's money):");
    for (name, players, paid, field_avg) in [
        (
            "45 players, 9 paid (two tables to the final)",
            45usize,
            9usize,
            2700.0,
        ),
        ("the bubble: 46 left, 45 paid", 46, 45, 2700.0),
        ("early: 900 left, 135 paid", 900, 135, 2700.0),
        ("deep: 60 left, 135 paid", 60, 135, 2700.0),
    ] {
        let others = others_of(11, players - 9, field_avg);
        // the bubble: the ladder pays 45 of 46, and the others are binned (field_icm's 32 bins)
        let ladder = ladder_of(paid);
        let t0 = Instant::now();
        let f = field_icm(&table, &others, &ladder, 20000, 1)?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let v = table_view(&table, &f)?;
        // the error against the spread: how far each seat's equity is from the table's lowest, compared
        let (mut lo, mut hi, mut err) = (1e9f64, -1e9f64, 0.0f64);
        for &x in &f.field[..9] {
            lo = lo.min(x);
            hi = hi.max(x);
        }
        for i in 0..9 {
            err = err.max((v[i] - f.field[i]).abs());
        }
        println!(
            "       {name:<46} payouts {:.2} {:.2} {:.2} .. {:.2}; largest gap {:.1}% of the spread; {ms:.0} ms",
            f.pay[0],
            f.pay[1],
            f.pay[2],
            f.pay[8],
            100.0 * err / (hi - lo).max(1e-12)
        );
        c.check(
            err < 0.10 * (hi - lo),
            &format!("{name}: the table's view within 10% of the spread"),
        );
        // the time limit holds for an optimised build; an unoptimised one is many times slower
        if !cfg!(debug_assertions) {
            c.check(ms < 250.0, &format!("{name}: under 250 ms"));
        }
    }
    c.finish();
    Ok(())
}

#[test]
fn big_field_payouts_fall() -> Result<(), String> {
    let mut c = Checks::new();
    let table = TABLE;
    {
        // early in a big field chips are close to money: the table's payouts lean to the winner of the table
        let others = vec![2700.0; 4000 - 9];
        let f = field_icm(&table, &others, &ladder_of(600), 20000, 1)?;
        println!(
            "       4,000 left, 600 paid: payouts {:.2} {:.2} {:.2} .. {:.2}",
            f.pay[0], f.pay[1], f.pay[2], f.pay[8]
        );
        c.check(
            f.pay[0] > f.pay[1] && f.pay[1] > f.pay[8],
            "4,000 left: the payouts fall with the table place",
        );
    }
    c.finish();
    Ok(())
}
