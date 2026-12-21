//! search-posterior's evidence: the book counts each opponent's moves by spot, and the counts become observed and
//! expected moves by group against the network's shares (prereg 2026-12-21-posterior-search).

use std::collections::BTreeMap;

use kestrel::connectors::opponents::{opponent_counts, OpponentBook, SeenAction};
use kestrel::core::ninemax_search::{cell_index, count_group, counts_from_cells, CELLS};

fn act(player: &str, street: i32, kind: &str) -> SeenAction {
    SeenAction {
        player: player.into(),
        street,
        kind: kind.into(),
    }
}

#[test]
fn book_counts_moves_by_spot() {
    let dir = std::env::temp_dir().join(format!("kestrel-posterior-{}", std::process::id()));
    let path = dir.join("opponents.json");
    let book = OpponentBook::new(path.to_str().unwrap());
    let players: Vec<String> = ["kestrel", "a", "b"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let acts = [
        act("a", 0, "raise"),
        act("b", 0, "call"),
        act("kestrel", 0, "fold"),
        act("a", 1, "bet"),
        act("b", 1, "fold"),
    ];
    book.record("p", &players, &acts, &BTreeMap::new(), &[], "kestrel");
    let flat = vec![[1.0 / 3.0; 3]; CELLS];
    let a = opponent_counts(&book.player("p", "a"), &flat).expect("a moved");
    let b = opponent_counts(&book.player("p", "b"), &flat).expect("b moved");
    // a: raised facing the blind with three players in, then bet first on the flop heads-up
    assert_eq!(a.obs[count_group(0, true)], [0.0, 0.0, 1.0]);
    assert_eq!(a.obs[count_group(1, false)], [0.0, 0.0, 1.0]);
    // b: called a raise, then folded to a bet
    assert_eq!(b.obs[count_group(0, true)], [0.0, 1.0, 0.0]);
    assert_eq!(b.obs[count_group(1, true)], [1.0, 0.0, 0.0]);
    let tot: f64 = b.exp.iter().flatten().sum();
    assert!((tot - 2.0).abs() < 1e-9, "every move expected once: {tot}");
    assert!(
        opponent_counts(&book.player("p", "kestrel"), &flat).is_none(),
        "our own moves are not counted"
    );
    book.flush();
    let again = OpponentBook::new(path.to_str().unwrap());
    assert_eq!(
        opponent_counts(&again.player("p", "b"), &flat),
        Some(b),
        "the counts survive a reload"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn counts_compare_with_the_reference() {
    let mut cells = vec![[0.0; 3]; CELLS];
    let k = cell_index(2, true, 1, 2);
    cells[k] = [8.0, 2.0, 0.0]; // folds 8 of 10 where the reference folds half
    let mut reference = vec![[1.0 / 3.0; 3]; CELLS];
    reference[k] = [0.5, 0.4, 0.1];
    let c = counts_from_cells(&cells, &reference);
    let g = count_group(2, true);
    assert_eq!(c.obs[g], [8.0, 2.0, 0.0]);
    for (x, y) in c.exp[g].iter().zip([5.0, 4.0, 1.0]) {
        assert!((x - y).abs() < 1e-9);
    }
}
