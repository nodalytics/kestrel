//! The ACPC heads-up action strings (`codec_acpc.cpp`): "b200c/kb400c/..." to tokens, to a heads-up spot, and an
//! option back to an action.

use crate::core::headsup::{card_from, HUAction, HUOption, HUSpot};

#[derive(Clone, Copy, Debug)]
pub struct Game {
    pub big: i64,
    pub stack: i64,
}

impl Default for Game {
    fn default() -> Self {
        Game {
            big: 100,
            stack: 20000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Token {
    pub kind: u8,
    pub to: i64,
}

/// the streets' tokens ('k', 'c', 'f', or 'b' with its total); Err as the C++ throws
pub fn tokens(a: &str) -> Result<Vec<Vec<Token>>, String> {
    let b = a.as_bytes();
    let mut st: Vec<Vec<Token>> = vec![vec![]];
    let mut k = 0;
    while k < b.len() {
        let ch = b[k];
        match ch {
            b'/' => {
                st.push(vec![]);
                k += 1;
            }
            b'b' => {
                let mut j = k + 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                if j == k + 1 {
                    return Err(format!("acpc: bet without an amount in {a}"));
                }
                let to = a[k + 1..j]
                    .parse::<i64>()
                    .map_err(|_| format!("acpc: bad amount in {a}"))?;
                st.last_mut()
                    .expect("one street at least")
                    .push(Token { kind: b'b', to });
                k = j;
            }
            b'k' | b'c' | b'f' => {
                st.last_mut()
                    .expect("one street at least")
                    .push(Token { kind: ch, to: 0 });
                k += 1;
            }
            _ => return Err(format!("acpc: unexpected '{}' in {a}", ch as char)),
        }
    }
    Ok(st)
}

/// the spot for the player at ACPC position pos (0 big blind, 1 small blind); Ok(None) when it is not that player's
/// turn or the hand is over
pub fn spot(
    action: &str,
    pos: i32,
    hole: &[String],
    board: &[String],
    g: &Game,
) -> Result<Option<HUSpot>, String> {
    let st = tokens(action)?;
    let mut s = HUSpot::default();
    let mut prev = [0i64; 2];
    let (mut street, mut last, mut raise_size) = ([0i64; 2], 0i64, g.big);
    let mut actor = 1usize;
    let mut over = false;
    for (si, toks) in st.iter().enumerate() {
        if si == 0 {
            street = [g.big, g.big / 2];
            actor = 1;
            last = g.big;
        } else {
            street = [0, 0];
            actor = 0;
            last = 0;
        }
        raise_size = g.big;
        let mut acts = vec![];
        for t in toks {
            acts.push(HUAction {
                player: 1 - actor as i32,
                kind: t.kind,
                to: t.to,
            });
            match t.kind {
                b'b' => {
                    raise_size = raise_size.max(t.to - last);
                    last = t.to;
                    street[actor] = t.to;
                }
                b'c' => street[actor] = last,
                b'f' => over = true,
                _ => {}
            }
            actor = 1 - actor;
        }
        s.streets.push(acts);
        if si + 1 < st.len() {
            prev[0] += street[0];
            prev[1] += street[1];
        }
    }
    if over || actor as i32 != pos {
        return Ok(None);
    }
    let p = pos as usize;
    let max_to = g.stack - prev[p];
    s.pot = prev[0] + prev[1] + street[0] + street[1];
    s.my_bet = street[p];
    s.their_bet = street[1 - p];
    s.my_stack = g.stack - prev[p] - street[p];
    s.their_stack = g.stack - prev[1 - p] - street[1 - p];
    s.me = 1 - pos;
    s.min_to = (last + raise_size).min(max_to);
    s.max_to = max_to;
    s.facing = street[p] < last;
    s.can_raise = s.min_to <= s.max_to && s.max_to > last;
    if hole.len() != 2 {
        return Err("acpc: two hole cards expected".into());
    }
    s.hole = [card_from(&hole[0])?, card_from(&hole[1])?];
    for c in board {
        s.board.push(card_from(c)?);
    }
    let want = [0usize, 3, 4, 5];
    if s.streets.len() > 4 || s.board.len() != want[s.streets.len() - 1] {
        return Err("acpc: the board does not match the street".into());
    }
    Ok(Some(s))
}

/// the ACPC action for an option in a spot
pub fn encode(o: &HUOption, s: &HUSpot) -> String {
    if o.kind == b'b' && s.can_raise {
        let to = if o.to < s.min_to {
            s.min_to
        } else if s.max_to < o.to {
            s.max_to
        } else {
            o.to
        };
        return format!("b{to}");
    }
    if o.kind == b'f' && s.facing {
        return "f".into();
    }
    if s.facing { "c" } else { "k" }.into()
}
