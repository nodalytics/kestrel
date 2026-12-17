//! The heads-up game (`headsup.cpp`). Ported so far: the card names, which the 9-max spots use too; the blueprint,
//! the re-solver and TexasSolver follow.

/// a card from its name, "As" or "Td" (the suit in either case): rank * 4 + suit, suits in the order c, d, h, s
pub fn card_from(s: &str) -> Result<i32, String> {
    let b = s.as_bytes();
    let bad = || format!("bad card: {s}");
    if b.len() != 2 {
        return Err(bad());
    }
    let r = b"23456789TJQKA"
        .iter()
        .position(|&c| c == b[0])
        .ok_or_else(bad)?;
    let u = b"cdhs"
        .iter()
        .position(|&c| c == b[1].to_ascii_lowercase())
        .ok_or_else(bad)?;
    Ok(r as i32 * 4 + u as i32)
}

/// a card's name
pub fn card_str(c: i32) -> String {
    let r = b"23456789TJQKA"[(c >> 2) as usize] as char;
    let s = b"cdhs"[(c & 3) as usize] as char;
    format!("{r}{s}")
}
