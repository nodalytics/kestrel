//! Practice tables (`practice.cpp`). Ported so far: the position names and the big-blind amounts, which the 9-max
//! spots use too; the practice table itself follows.

use super::table::BB;

/// each Kestrel seat's position name at an n-handed table: 0 the small blind, 1 the big blind, the button last
pub fn position_names(n: usize) -> Vec<String> {
    const NINE: [&str; 9] = ["SB", "BB", "UTG", "UTG+1", "MP", "LJ", "HJ", "CO", "BTN"];
    let mut pos = vec![String::new(); 9];
    if n == 2 {
        pos[0] = "BTN/SB".into();
        pos[1] = "BB".into();
        return pos;
    }
    pos[0] = "SB".into();
    pos[1] = "BB".into();
    for k in 0..n.saturating_sub(2) {
        let s = 9 - (n - 2) + k;
        pos[s] = NINE[s].into();
    }
    pos
}

/// chips in big blinds, as "2" or "2.5"
pub fn bb_str(chips: f64) -> String {
    let x = chips / BB as f64;
    if (x - x.round()).abs() < 1e-9 {
        format!("{x:.0}")
    } else {
        format!("{x:.1}")
    }
}
