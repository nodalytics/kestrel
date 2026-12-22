//! Frame → action-log synthesis + hand-id (Phase 1b-ii, Milestone 2).
//!
//! `HandTracker` turns a sequence of per-frame `FrameState`s (parsed from the desktop reader's
//! shaped doc) into the betting action log + a stable hand id + pre-blind stacks for the current
//! hand — exactly what Kestrel's structured codec rebuilds a hand's betting tree from. It is a
//! faithful Rust port of glance's proven `HandTracker` (`glance/core/src/hand_tracker.cpp`),
//! adapted to string seat ids (the F-seat convention "1".."3", hero = "1"), with the `Allin` kind
//! and a reconciliation gate (Task 6) added.
//!
//! It is STATEFUL across frames (feed it every `state` poll) and PURE over `FrameState` (no image,
//! no transport handle, no I/O), so it is fully unit-testable with synthetic sequences.
//!
//! Money-safety (design §5): it never fabricates. When a hand cannot be inferred from a clean
//! start, `hand_id()` is `None` and `actions()` is empty — the session simply keeps observing
//! rather than being fed a fictitious history. A `to` is only ever the value actually read.

use std::collections::BTreeMap;

/// A single inferred betting action in a hand's action log. Blinds/antes are NOT actions here —
/// the codec posts them from sb/bb/ante + the button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActKind {
    Fold,
    Check,
    Call,
    Bet,
    Raise,
    Allin,
}

impl ActKind {
    /// the wire word the structured codec expects (matches `session.rs`'s allow-list).
    pub fn as_str(self) -> &'static str {
        match self {
            ActKind::Fold => "fold",
            ActKind::Check => "check",
            ActKind::Call => "call",
            ActKind::Bet => "bet",
            ActKind::Raise => "raise",
            ActKind::Allin => "allin",
        }
    }
}

/// One synthesized action: who acted, on what street, the kind, and (for sized actions) the
/// actor's street total after it. `to`/`left` are `None` unless actually read — never fabricated.
#[derive(Clone, Debug, PartialEq)]
pub struct SynthAction {
    pub player: String,
    pub street: u8,
    pub kind: ActKind,
    pub to: Option<f64>,
    pub left: Option<f64>,
}

/// One seat as read on a single frame. `stack`/`bet` are `None` when unread; `in_hand` is
/// `None` when the fold signal was ambiguous (design §7).
#[derive(Clone, Debug, PartialEq)]
pub struct SeatFrame {
    pub id: String,
    pub stack: Option<f64>,
    pub bet: Option<f64>,
    pub in_hand: Option<bool>,
}

/// One frame of table state, parsed from the M1 shaped doc.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameState {
    /// seats in table order (increasing id = direction of play).
    pub seats: Vec<SeatFrame>,
    pub board: Vec<String>,
    /// hero's hole cards.
    pub hole: Vec<String>,
    pub pot: Option<f64>,
    pub button: Option<String>,
    pub sb: Option<f64>,
    pub bb: Option<f64>,
    pub ante: Option<f64>,
}

/// Synthesizes a hand's action log + hand id + pre-blind stacks across frames.
#[derive(Default)]
pub struct HandTracker {
    /// 0 until a hand has been tracked from a clean start; increments per new deal.
    hand_counter: u64,
    /// whether a clean-started hand is currently tracked.
    started: bool,
    /// the tracked hand's hero hole cards (for new-deal detection).
    hero_cards: Vec<String>,
    /// pre-blind stack per seat id (stack+bet at the clean-start frame), for in-hand seats with
    /// both numbers read.
    start_stacks: BTreeMap<String, f64>,
    /// the current hand's inferred action log, in order.
    actions: Vec<SynthAction>,
    /// last-seen street bet per seat id.
    last_bet: BTreeMap<String, f64>,
    /// best-known in-hand state per seat id (a fold is recorded only on a confident true→false).
    in_hand: BTreeMap<String, bool>,
    /// highest street bet seen on the current street.
    street_max: f64,
    /// current street: 0=preflop, 1=flop, 2=turn, 3=river.
    street: u8,
    /// the tracked hand's button seat id.
    button: Option<String>,
    /// seat ids in table order, captured at the clean start (for first-to-act ordering).
    seat_order: Vec<String>,
}

impl HandTracker {
    /// Consume one frame, updating the current hand (and starting a new one on a fresh deal).
    pub fn observe(&mut self, frame: &FrameState) {
        if self.is_new_hand(frame) {
            self.begin_hand(frame);
            return;
        }
        if !self.started {
            return; // no clean-started hand to attribute against
        }
        self.attribute(frame);
    }

    /// Attribute this frame's per-seat deltas to actions (design §8.4). Single-street here; street
    /// transitions, the check-around and clockwise multi-action ordering land in Task 4.
    fn attribute(&mut self, f: &FrameState) {
        for s in &f.seats {
            let id = &s.id;
            let was_in = self.in_hand.get(id).copied().unwrap_or(false);
            // A fold: a seat that was in the hand and is now CONFIDENTLY out. An unread/ambiguous
            // in-hand signal (`None`) leaves the seat UNCHANGED — never a fold on a weak read.
            if was_in && s.in_hand == Some(false) {
                self.actions.push(SynthAction {
                    player: id.clone(),
                    street: self.street,
                    kind: ActKind::Fold,
                    to: None,
                    left: None,
                });
                self.in_hand.insert(id.clone(), false);
                continue;
            }
            let still_in = s.in_hand.unwrap_or(was_in);
            // out of the hand, or an unread bet → no bet attribution (never a fabricated `to`).
            let Some(cur) = s.bet.filter(|_| still_in) else {
                continue;
            };
            let last = self.last_bet.get(id).copied().unwrap_or(0.0);
            if cur <= last {
                continue; // no rise → nothing to attribute this frame
            }
            let prev_max = self.street_max;
            let (kind, left) = if cur > prev_max {
                self.street_max = cur;
                // all-in refinement: a new-max bet/raise that empties the actor's stack is an
                // all-in. If the stack-to-zero is not read, the plain bet/raise still stands.
                if s.stack == Some(0.0) {
                    (ActKind::Allin, Some(0.0))
                } else if prev_max <= 0.0 {
                    (ActKind::Bet, None)
                } else {
                    (ActKind::Raise, None)
                }
            } else {
                // rose only to (or below) the current max: a call — including a short all-in call,
                // which stays a `call` (its `to` < max), never an `allin` (design §8.5).
                (ActKind::Call, None)
            };
            self.actions.push(SynthAction {
                player: id.clone(),
                street: self.street,
                kind,
                to: Some(cur),
                left,
            });
            self.last_bet.insert(id.clone(), cur);
        }
    }

    /// Forget the current hand entirely (`hand_id()` returns to `None`).
    pub fn reset(&mut self) {
        *self = HandTracker::default();
    }

    /// `None` until a hand is tracked from a clean start; otherwise the monotonic counter as a
    /// string (the session only needs change-detection).
    pub fn hand_id(&self) -> Option<String> {
        if self.started {
            Some(self.hand_counter.to_string())
        } else {
            None
        }
    }

    /// The current hand's inferred action log, in order.
    pub fn actions(&self) -> &[SynthAction] {
        &self.actions
    }

    /// Pre-blind stack for a seat id (stack+bet frozen at the clean-start frame), or `None` if
    /// that seat's stack or bet was unread (or no clean hand is tracked).
    pub fn start_stack(&self, id: &str) -> Option<f64> {
        self.start_stacks.get(id).copied()
    }

    /// A clean new deal: board empty, hero hole read, and no pre-deal voluntary action.
    fn is_new_hand(&self, f: &FrameState) -> bool {
        if !f.board.is_empty() {
            return false; // a clean start has an empty board
        }
        if f.hole.is_empty() {
            return false; // no hero cards read → can't anchor a deal
        }
        // Primary: the hero's hole cards differ from the tracked hand. Secondary: the board reset
        // to empty after we had reached a later street (board only grows within a hand).
        let primary = f.hole != self.hero_cards;
        let secondary = self.started && self.street >= 1;
        if !primary && !secondary {
            return false;
        }
        // A clean start also means no voluntary action yet: no seat has put in MORE than the big
        // blind. We'd otherwise join mid-hand and invent a history, so (when the bb was read) treat
        // an over-the-BB bet as a mid-hand join.
        if let Some(bb) = f.bb {
            for s in &f.seats {
                if let Some(bet) = s.bet {
                    if bet > bb {
                        return false;
                    }
                }
            }
        }
        // Secondary (board-reset) guard: a genuine fresh deal has only the blinds+antes in the pot.
        // When the pot was read and clearly exceeds that, an empty board is a transient board
        // misread mid-hand, not a new deal. The primary signal is NOT gated: changed hole cards are
        // a new deal regardless of the pot.
        if secondary && !primary {
            if let (Some(pot), Some(bb)) = (f.pot, f.bb) {
                let forced = f.sb.unwrap_or(0.0) + bb + f.ante.unwrap_or(0.0);
                if pot > forced + bb {
                    return false;
                }
            }
        }
        true
    }

    /// Whether a seat is dealt in at the clean start: the read value, else presumed in iff it has
    /// a positive stack (a seated, chipped player at a fresh deal). A busted/sitting-out seat
    /// (stack 0 or an explicit `in_hand: false`) is out.
    fn dealt_in(s: &SeatFrame) -> bool {
        s.in_hand
            .unwrap_or_else(|| s.stack.is_some_and(|v| v > 0.0))
    }

    /// Reset per-hand state, bump the hand counter, and capture pre-blind stacks.
    fn begin_hand(&mut self, f: &FrameState) {
        self.hand_counter += 1;
        self.started = true;
        self.actions.clear();
        self.hero_cards = f.hole.clone();
        self.start_stacks.clear();
        self.last_bet.clear();
        self.in_hand.clear();
        self.street_max = 0.0;
        self.street = 0;
        self.button = f.button.clone();
        self.seat_order = f.seats.iter().map(|s| s.id.clone()).collect();
        for s in &f.seats {
            let dealt = Self::dealt_in(s);
            self.in_hand.insert(s.id.clone(), dealt);
            let bet = s.bet.unwrap_or(0.0);
            self.last_bet.insert(s.id.clone(), bet);
            if bet > self.street_max {
                self.street_max = bet;
            }
            // Pre-blind stack = what's behind now plus what's already in front (the blind).
            // Capture only for a dealt-in seat whose stack AND bet were both read.
            if dealt {
                if let (Some(stack), Some(b)) = (s.stack, s.bet) {
                    self.start_stacks.insert(s.id.clone(), stack + b);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seat(id: &str, stack: Option<f64>, bet: Option<f64>, in_hand: Option<bool>) -> SeatFrame {
        SeatFrame {
            id: id.into(),
            stack,
            bet,
            in_hand,
        }
    }

    /// a clean 3-max preflop frame: button seat "1", SB "2" (5), BB "3" (10), hero hole given.
    fn clean_preflop(hole: &[&str]) -> FrameState {
        FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(90.0), Some(10.0), Some(true)),
            ],
            board: vec![],
            hole: hole.iter().map(|s| s.to_string()).collect(),
            pot: Some(15.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        }
    }

    #[test]
    fn clean_preflop_starts_a_hand_with_preblind_stacks() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        assert_eq!(t.hand_id(), Some("1".into()));
        // pre-blind = stack + already-posted blind.
        assert_eq!(t.start_stack("1"), Some(200.0)); // button, no blind
        assert_eq!(t.start_stack("2"), Some(100.0)); // 95 + 5 SB
        assert_eq!(t.start_stack("3"), Some(100.0)); // 90 + 10 BB
        assert!(t.actions().is_empty()); // no attribution yet (Tasks 3–4)
    }

    #[test]
    fn re_observing_the_same_frame_keeps_the_hand_id() {
        let mut t = HandTracker::default();
        let f = clean_preflop(&["Ah", "Kd"]);
        t.observe(&f);
        t.observe(&f);
        assert_eq!(t.hand_id(), Some("1".into())); // not bumped — same deal
    }

    #[test]
    fn hero_cards_change_bumps_the_hand_and_clears_the_log() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        t.observe(&clean_preflop(&["7c", "7d"])); // a new deal, empty board, different hole
        assert_eq!(t.hand_id(), Some("2".into()));
        assert!(t.actions().is_empty());
        assert_eq!(t.start_stack("1"), Some(200.0));
    }

    #[test]
    fn busted_seat_has_no_start_stack() {
        let mut t = HandTracker::default();
        let mut f = clean_preflop(&["Ah", "Kd"]);
        // seat "3" busted out: stack 0 and not in the hand.
        f.seats[2] = seat("3", Some(0.0), Some(0.0), Some(false));
        t.observe(&f);
        assert_eq!(t.start_stack("3"), None); // no pre-blind for a seat not in the hand
        assert_eq!(t.start_stack("1"), Some(200.0)); // the others still captured
    }

    /// a preflop frame (board empty, hole unchanged so it is NOT a new deal) with the given seats.
    fn preflop_with(seats: Vec<SeatFrame>) -> FrameState {
        FrameState {
            seats,
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: None,
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        }
    }

    #[test]
    fn open_raise_fold_call_single_actions() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"])); // BTN "1" 0, SB "2" 5, BB "3" 10
                                                  // seat 3 opens to 60.
        t.observe(&preflop_with(vec![
            seat("1", Some(200.0), Some(0.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(40.0), Some(60.0), Some(true)),
        ]));
        // seat 2 folds.
        t.observe(&preflop_with(vec![
            seat("1", Some(200.0), Some(0.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(false)),
            seat("3", Some(40.0), Some(60.0), Some(true)),
        ]));
        // seat 1 calls to 60.
        t.observe(&preflop_with(vec![
            seat("1", Some(140.0), Some(60.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(false)),
            seat("3", Some(40.0), Some(60.0), Some(true)),
        ]));
        assert_eq!(
            t.actions(),
            &[
                SynthAction {
                    player: "3".into(),
                    street: 0,
                    kind: ActKind::Raise,
                    to: Some(60.0),
                    left: None
                },
                SynthAction {
                    player: "2".into(),
                    street: 0,
                    kind: ActKind::Fold,
                    to: None,
                    left: None
                },
                SynthAction {
                    player: "1".into(),
                    street: 0,
                    kind: ActKind::Call,
                    to: Some(60.0),
                    left: None
                },
            ]
        );
    }

    #[test]
    fn three_bet_single_actions() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // seat 3 raises to 60.
        t.observe(&preflop_with(vec![
            seat("1", Some(200.0), Some(0.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(40.0), Some(60.0), Some(true)),
        ]));
        // seat 1 three-bets to 180.
        t.observe(&preflop_with(vec![
            seat("1", Some(20.0), Some(180.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(40.0), Some(60.0), Some(true)),
        ]));
        // seat 3 calls to 180.
        t.observe(&preflop_with(vec![
            seat("1", Some(20.0), Some(180.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(10.0), Some(180.0), Some(true)),
        ]));
        assert_eq!(
            t.actions(),
            &[
                SynthAction {
                    player: "3".into(),
                    street: 0,
                    kind: ActKind::Raise,
                    to: Some(60.0),
                    left: None
                },
                SynthAction {
                    player: "1".into(),
                    street: 0,
                    kind: ActKind::Raise,
                    to: Some(180.0),
                    left: None
                },
                SynthAction {
                    player: "3".into(),
                    street: 0,
                    kind: ActKind::Call,
                    to: Some(180.0),
                    left: None
                },
            ]
        );
    }

    #[test]
    fn allin_raise_emits_allin_with_left_zero() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // seat 3 shoves: bet rises to a new max AND its stack is read 0.
        t.observe(&preflop_with(vec![
            seat("1", Some(200.0), Some(0.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(0.0), Some(100.0), Some(true)),
        ]));
        assert_eq!(
            t.actions(),
            &[SynthAction {
                player: "3".into(),
                street: 0,
                kind: ActKind::Allin,
                to: Some(100.0),
                left: Some(0.0)
            }]
        );
    }

    #[test]
    fn short_allin_call_below_max_is_a_call_not_allin() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // seat 1 raises big to 100.
        t.observe(&preflop_with(vec![
            seat("1", Some(100.0), Some(100.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(90.0), Some(10.0), Some(true)),
        ]));
        // seat 2 is all-in for only 40 (below the 100 max): a short all-in CALL, not `allin`.
        t.observe(&preflop_with(vec![
            seat("1", Some(100.0), Some(100.0), Some(true)),
            seat("2", Some(0.0), Some(40.0), Some(true)),
            seat("3", Some(90.0), Some(10.0), Some(true)),
        ]));
        assert_eq!(
            t.actions(),
            &[
                SynthAction {
                    player: "1".into(),
                    street: 0,
                    kind: ActKind::Raise,
                    to: Some(100.0),
                    left: None
                },
                SynthAction {
                    player: "2".into(),
                    street: 0,
                    kind: ActKind::Call,
                    to: Some(40.0),
                    left: None
                },
            ]
        );
    }

    #[test]
    fn unread_rising_bet_attributes_no_action() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // seat 3's bet is unread (None) — no action may be attributed, no `to` fabricated.
        t.observe(&preflop_with(vec![
            seat("1", Some(200.0), Some(0.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(40.0), None, Some(true)),
        ]));
        assert!(t.actions().is_empty());
    }

    #[test]
    fn mid_hand_first_frame_starts_no_hand() {
        // a first frame with a flopped board is a mid-hand join: no clean start, no hand id.
        let mut t = HandTracker::default();
        let mut f = clean_preflop(&["Ah", "Kd"]);
        f.board = vec!["2c".into(), "7d".into(), "9h".into()];
        t.observe(&f);
        assert_eq!(t.hand_id(), None);
        assert!(t.actions().is_empty());
    }
}
