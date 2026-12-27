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

use std::collections::{BTreeMap, BTreeSet};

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

/// The tracker's explicit verdict on a single observed frame — what the connector may safely do
/// with it. The STATE op surfaces a hand for every outcome EXCEPT `Failed`; the ACT path proceeds
/// only on `NewHand`/`Reconciled` (a positively-reconciled hand in play), never on `Inconclusive`
/// (felt reads incomplete — safe to read, not to act on), `Failed` (contradicts the felt), or
/// `NoHand`. This makes "ok to act" an EXPLICIT positive verdict, not merely a non-null hand id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameOutcome {
    /// no clean-started hand is tracked (nothing to surface or act on).
    NoHand,
    /// a clean-start deal began this frame, positively reconciled against the posted blinds.
    NewHand,
    /// an in-play hand whose synthesized log agrees with the felt (a COMPLETE chip check passed).
    Reconciled,
    /// an in-play hand the gate could not verify (felt reads incomplete) — surfaced as state, but
    /// NOT safe to act on (design A4: never reject state for missing data, never act on an
    /// unverified frame).
    Inconclusive,
    /// an in-play hand whose log contradicted the felt — this frame's advance was rolled back and
    /// is never surfaced.
    Failed,
}

/// Three-state result of the chip-conservation gate on an in-play frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReconcileState {
    /// a COMPLETE invariant (a both-sides-read seat, or the full pot check) passed within tolerance.
    Pass,
    /// no complete invariant could be checked (the felt reads were incomplete).
    Inconclusive,
    /// a complete invariant was out of tolerance — the log contradicts the felt.
    Fail,
}

/// Result of the clean-start reconciliation (see [`HandTracker::clean_start_state`]). Like a verdict,
/// but a `Fresh` carries the resolved blind level and dealt-in seat count so the caller can REFRESH
/// the carried blind anchor from a non-circular (read, or derived-multiway) deal.
enum CleanStart {
    /// a positively-reconciled fresh pre-action deal: carries the resolved blinds, the dealt-in seat
    /// count `n`, and whether the blinds were DERIVED (vs read).
    Fresh {
        sb: f64,
        bb: f64,
        n: usize,
        derived: bool,
        /// derived from a post that left its seat all-in: it may be short of the level
        short_post: bool,
    },
    /// the deal could not be fully verified — a felt read was missing/partial, or (heads-up and
    /// derived) there was no usable blind anchor to reconcile the two blind bets against.
    Inconclusive,
    /// a complete invariant was out of tolerance: the frame is not a fresh pre-action deal.
    Fail,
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

/// Default chip tolerance for the reconciliation gate (one whole chip); calibratable per skin.
pub const DEFAULT_CHIP_TOL: f64 = 1.0;

/// Consecutive confident out-reads required before a fold is trusted (corroborated) and may appear in
/// a positively-reconciled, actionable frame. A fold moves no chips, so the chip gate cannot validate
/// it — a single `in_hand` misread would otherwise forge (or drop) a fold on a Pass frame. Temporal
/// redundancy is the only check: 2 agrees with the ~continuous frame poll (≈1 withheld frame per
/// genuine fold) while rejecting a lone misread.
pub const FOLD_CONFIRM_FRAMES: u32 = 2;

/// Synthesizes a hand's action log + hand id + pre-blind stacks across frames.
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
    /// last-seen street bet per seat id (current street).
    last_bet: BTreeMap<String, f64>,
    /// chips each seat committed on COMPLETED streets (moved from `last_bet` at each street turn),
    /// so the reconciliation gate can compute a seat's total committed = `committed + last_bet`.
    committed: BTreeMap<String, f64>,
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
    /// chip tolerance for the reconciliation gate (config; preserved across `reset`).
    chip_tol: f64,
    /// when set, a clean-start deal whose blinds are not displayed (`sb`/`bb` unread) derives them
    /// from the clean-start bet pattern — the two blind-position bets (config; preserved across
    /// `reset`). Off by default: fail-closed to a blind read. See `clean_start_state`.
    derive_blinds: bool,
    /// the last VALIDATED blind level `(sb, bb)`, carried across deals as an EXTERNAL anchor so a
    /// DERIVED heads-up clean start can be reconciled. Heads-up, both dealt-in seats are blinds, so
    /// nothing internal to a 2-handed frame separates a fresh `[sb, bb]` from a mid-action `[x, y]`
    /// with `x + y == pot`; the anchor supplies the missing external reference (see
    /// `clean_start_state`). Set ONLY from a non-circular source — a DERIVED MULTIWAY (`n >= 3`) deal
    /// (whose non-blind witness validates the derivation) or a READ-blind deal (any seat count) — and
    /// REFRESHED on each such deal, so it tracks the tournament clock's rising levels (it holds the
    /// level at the last multiway deal before the table collapsed to heads-up). A derived heads-up
    /// start reconciles against it but never overwrites it (that would be circular). `None` until a
    /// level is established. Preserved across `drop_hand` (a within-hand invalidation does not change
    /// the table's blind level); cleared by `reset` (a fresh tracker / new table).
    blind_anchor: Option<(f64, f64)>,
    /// the tracked hand's `(sb, bb)`, as read or derived at its clean start; `None` when a derived one
    /// came from an all-in post, which does not show the level
    hand_blinds: Option<(f64, f64)>,
    /// the verdict on the most recently observed frame (for the act path's positive-reconciliation
    /// gate; see `FrameOutcome`).
    last_outcome: FrameOutcome,
    /// seats whose fold has been CONFIRMED by `FOLD_CONFIRM_FRAMES` consecutive confident out-reads.
    /// A corroborated fold is permanent: a later lone `Some(true)` misread must NOT resurrect a
    /// genuinely-folded seat (adversarial review C1). Cleared per hand.
    corroborated_out: BTreeSet<String>,
    /// consecutive confident `Some(false)` reads per seat (reset by a `Some(true)` or an unread
    /// `None`). A fold is corroborated once its seat reaches `FOLD_CONFIRM_FRAMES`. Cleared per hand.
    out_streak: BTreeMap<String, u32>,
    /// consecutive confident `Some(true)` reads per seat that has a PROVISIONAL, current-street fold —
    /// a candidate reversal. A reversal is committed (fold dropped, seat restored) only once this
    /// reaches `FOLD_CONFIRM_FRAMES`, so a lone in-read can't un-fold a seat (reversal is as untrusted
    /// as a fold); reset by a `Some(false)`/`None` or a conflict. Cleared per hand.
    in_streak: BTreeMap<String, u32>,
    /// set within `attribute` when a confident `Some(true)` contradicts a corroborated or
    /// cross-street fold — a vision conflict the frame must be withheld for (rolled back,
    /// non-actionable). Transient: read and cleared by `observe_inner`.
    frame_conflict: bool,
    /// set within `attribute` while a reversal is unconfirmed (a provisional fold is being disputed by
    /// in-reads) or on the frame one commits: the seat's return is not yet trusted, so the frame is
    /// non-actionable even if its log reconciles. Transient: read and cleared by `observe_inner`.
    frame_unsettled: bool,
    /// set (sticky, per hand) when a PROVISIONAL fold is contradicted by a confident in-read on a
    /// DIFFERENT street than the fold: we then cannot trust which street the seat actually folded on,
    /// so the whole hand is non-actionable until the next clean deal rather than corroborate a
    /// possibly wrong-street fold. Cleared per hand.
    tainted: bool,
}

impl Default for HandTracker {
    fn default() -> Self {
        HandTracker {
            hand_counter: 0,
            started: false,
            hero_cards: Vec::new(),
            start_stacks: BTreeMap::new(),
            actions: Vec::new(),
            last_bet: BTreeMap::new(),
            committed: BTreeMap::new(),
            in_hand: BTreeMap::new(),
            street_max: 0.0,
            street: 0,
            button: None,
            seat_order: Vec::new(),
            chip_tol: DEFAULT_CHIP_TOL,
            derive_blinds: false,
            blind_anchor: None,
            hand_blinds: None,
            last_outcome: FrameOutcome::NoHand,
            corroborated_out: BTreeSet::new(),
            out_streak: BTreeMap::new(),
            in_streak: BTreeMap::new(),
            frame_conflict: false,
            frame_unsettled: false,
            tainted: false,
        }
    }
}

impl HandTracker {
    /// Build a tracker with an explicit reconciliation chip tolerance. A non-finite or negative
    /// value is clamped to the default (a NaN tolerance would make every `> tol` comparison false
    /// and defeat the gate); callers that read config should also validate it at load.
    pub fn with_chip_tol(chip_tol: f64) -> Self {
        let chip_tol = if chip_tol.is_finite() && chip_tol >= 0.0 {
            chip_tol
        } else {
            DEFAULT_CHIP_TOL
        };
        HandTracker {
            chip_tol,
            ..HandTracker::default()
        }
    }

    /// Enable deriving unread blinds from the clean-start bet pattern (see `clean_start_state`).
    /// Chainable onto `with_chip_tol` or `default`. Off by default (fail-closed to a blind read).
    pub fn derive_blinds_from_bets(mut self, on: bool) -> Self {
        self.derive_blinds = on;
        self
    }

    /// Consume one frame, updating the current hand (and starting a new one on a fresh deal), and
    /// return an explicit `FrameOutcome` verdict (what the connector may safely do with this frame):
    ///
    /// - `NewHand` — a clean-start deal POSITIVELY reconciled against the posted blinds (pot and
    ///   every dealt-in seat read and the check passed) began.
    /// - `Reconciled` — an in-play hand whose synthesized log passed a COMPLETE chip-conservation
    ///   check against the felt (everything needed was read AND checked).
    /// - `Inconclusive` — a hand (fresh or in-play) the gate could NOT fully verify because a felt
    ///   read was missing/partial. The caller idles (emits a null hand) — unverified is not
    ///   actionable; it is not a contradiction, so the tracked hand survives and can reconcile on a
    ///   later complete frame.
    ///
    /// KNOWN LIMITATION (security review Finding 1 — must fix before the act path goes live): an
    /// Inconclusive frame still accumulates this frame's attribution (design A4 "pass unread values
    /// through"), so a *chip-neutral* phantom fold — an `in_hand` true→false vision misread, which
    /// chip-conservation cannot catch and which `in_hand` never un-sets within a hand — persists and
    /// can resurface on a later Pass frame as a fabricated fold. A blanket rollback on Inconclusive
    /// would reverse A4 and drop legitimate actions first seen on a partial frame; the correct fix is
    /// fold corroboration (make `in_hand` recoverable when a folded seat reads in again). See the
    /// ignored repro `phantom_fold_on_an_inconclusive_frame_does_not_leak_into_a_later_reconciled_log`.
    /// - `Failed` — a hand whose log contradicted the felt; this frame's advance is rolled back and
    ///   the caller idles (design §8.6).
    /// - `NoHand` — no trustworthy hand is tracked (none started, a bogus deal was dropped, or the
    ///   hole identity changed out from under the tracked hand).
    ///
    /// Net money-safety invariant (security review, three-state end to end): ONLY a positively
    /// reconciled frame (`NewHand`/`Reconciled`) is surfaced and actionable; anything unread/partial
    /// is `Inconclusive` (idle, hand=null); a contradiction is `Failed` (drop/idle). The last verdict
    /// is stored (see [`HandTracker::last_outcome`]) for the act path's gate.
    pub fn observe(&mut self, frame: &FrameState) -> FrameOutcome {
        let outcome = self.observe_inner(frame);
        self.last_outcome = outcome;
        outcome
    }

    fn observe_inner(&mut self, frame: &FrameState) -> FrameOutcome {
        if self.is_new_hand(frame) {
            // A deal must also reconcile with the posted blinds (forced-pot guard on EVERY new-hand
            // signal). Three-state: Fail ⇒ a bogus/mid-hand frame masquerading as a deal — DROP any
            // tracked hand and surface nothing; Inconclusive ⇒ the deal is not fully read, so we do
            // NOT freeze a baseline from it (no begin_hand) — keep it PENDING (drop any stale hand)
            // and re-evaluate when a complete clean-start frame arrives; Pass ⇒ a positively
            // reconciled fresh deal, the only frame we baseline a new hand from.
            return match self.clean_start_state(frame) {
                CleanStart::Fail => {
                    self.drop_hand();
                    FrameOutcome::NoHand
                }
                CleanStart::Inconclusive => {
                    // Do not begin a hand off an incomplete deal (would freeze a partial baseline).
                    self.drop_hand();
                    FrameOutcome::Inconclusive
                }
                CleanStart::Fresh {
                    sb,
                    bb,
                    n,
                    derived,
                    short_post,
                } => {
                    self.begin_hand(frame);
                    self.hand_blinds = (!short_post).then_some((sb, bb));
                    // Refresh the carried blind anchor from a NON-CIRCULAR source only: a read-blind
                    // deal (any `n`), or a DERIVED MULTIWAY (`n >= 3`) deal whose non-blind witness
                    // validated the derivation. A derived HEADS-UP fresh deal was itself reconciled
                    // AGAINST the anchor, so it carries no independent level information — never
                    // overwrite the anchor from it (that would make the carry circular).
                    if !derived || n >= 3 {
                        self.blind_anchor = Some((sb, bb));
                    }
                    FrameOutcome::NewHand
                }
            };
        }
        if !self.started {
            return FrameOutcome::NoHand; // no clean-started hand to attribute against
        }
        // Hand-identity guard: a COMPLETE two-card hole that differs from the tracked hand means this
        // frame is a DIFFERENT hand we did NOT accept as a clean start (e.g. an over-the-BB bet or a
        // non-empty board rejected it). Never attribute/reconcile it against the old hand — drop and
        // idle until a clean deal is seen.
        if frame.hole.len() == 2 && frame.hole != self.hero_cards {
            self.drop_hand();
            return FrameOutcome::NoHand;
        }
        // Snapshot the per-frame mutable state so the reconciliation gate can withhold (roll back)
        // this frame's advancement if the synthesized log ends up contradicting the felt.
        let snap = (
            self.actions.clone(),
            self.last_bet.clone(),
            self.committed.clone(),
            self.in_hand.clone(),
            self.street,
            self.street_max,
        );
        self.attribute(frame);
        // A confident `Some(true)` (or unread `None`) read is evidence the seat is NOT out, so it
        // breaks the fold-confirmation streak — on EVERY in-play frame, even ones withheld below
        // (chip Fail / vision conflict) whose attribution is rolled back. The streak lives outside the
        // rollback snapshot precisely so an in-read always counts against confirming a fold (finding 1).
        self.reset_in_read_streaks(frame);
        // A vision conflict detected during attribution (a confident Some(true) over a corroborated
        // or cross-street fold) cannot be resolved from this frame: withhold it entirely — restore the
        // pre-frame state and surface a non-actionable Inconclusive, leaving the log unchanged.
        if self.frame_conflict {
            self.frame_conflict = false;
            self.frame_unsettled = false;
            let (actions, last_bet, committed, in_hand, street, street_max) = snap;
            self.actions = actions;
            self.last_bet = last_bet;
            self.committed = committed;
            self.in_hand = in_hand;
            self.street = street;
            self.street_max = street_max;
            return FrameOutcome::Inconclusive;
        }
        let verdict = self.reconcile_state(frame);
        if verdict == ReconcileState::Fail {
            self.frame_unsettled = false;
            let (actions, last_bet, committed, in_hand, street, street_max) = snap;
            self.actions = actions;
            self.last_bet = last_bet;
            self.committed = committed;
            self.in_hand = in_hand;
            self.street = street;
            self.street_max = street_max;
            return FrameOutcome::Failed; // withheld: the caller must not surface this hand/actions
        }
        // A fold is confirmed ONLY by positively-reconciled (Pass) out-reads: an out-read on an
        // Inconclusive frame has not been validated by the chip gate, so it must not count toward
        // confirmation (finding 3). On Pass, advance each out-seat's streak and promote at the
        // threshold. (In-reads were already reset above, on every frame.)
        if verdict == ReconcileState::Pass {
            self.confirm_out_reads(frame);
        }
        // Actionable (Reconciled) ONLY when the chips positively reconcile AND no fold is unsettled
        // this frame (just recorded/reversed) or still awaiting confirmation. A fold is chip-invisible,
        // so it needs `FOLD_CONFIRM_FRAMES` consecutive confident out-reads before it can appear in a
        // reconciled, actionable log — otherwise a single `in_hand` misread would forge or drop one.
        let actionable = verdict == ReconcileState::Pass
            && !self.frame_unsettled
            && !self.has_uncorroborated_fold()
            && !self.tainted; // a fold disputed across a street poisons the whole hand
        self.frame_unsettled = false;
        if actionable {
            FrameOutcome::Reconciled
        } else {
            FrameOutcome::Inconclusive
        }
    }

    /// Reset the confirmation streak for every seat NOT read confidently out this frame. A confident
    /// `Some(true)` or an unread `None` breaks the run of consecutive out-reads. Runs on every in-play
    /// frame, including ones later withheld, so an in-read always counts as evidence the seat is live
    /// (finding 1); a seat genuinely read out keeps its streak.
    fn reset_in_read_streaks(&mut self, f: &FrameState) {
        for s in &f.seats {
            if s.in_hand != Some(false) {
                self.out_streak.insert(s.id.clone(), 0);
            }
        }
    }

    /// Advance each confidently-out seat's streak and corroborate a fold once its seat reaches
    /// `FOLD_CONFIRM_FRAMES`. Called ONLY on positively-reconciled (Pass) frames (finding 3): a fold
    /// is confirmed solely by chip-reconciled out-reads, never by an unverified one. In-reads are
    /// handled by `reset_in_read_streaks`.
    fn confirm_out_reads(&mut self, f: &FrameState) {
        for s in &f.seats {
            if s.in_hand == Some(false) {
                let n = self.out_streak.get(&s.id).copied().unwrap_or(0) + 1;
                self.out_streak.insert(s.id.clone(), n);
                if n >= FOLD_CONFIRM_FRAMES
                    && self
                        .actions
                        .iter()
                        .any(|a| a.player == s.id && a.kind == ActKind::Fold)
                {
                    self.corroborated_out.insert(s.id.clone());
                }
            }
        }
    }

    /// Whether any fold in the log is not yet corroborated (confirmed over `FOLD_CONFIRM_FRAMES`
    /// consecutive confident out-reads). Such a frame is never actionable.
    fn has_uncorroborated_fold(&self) -> bool {
        self.actions
            .iter()
            .any(|a| a.kind == ActKind::Fold && !self.corroborated_out.contains(&a.player))
    }

    /// A frame that cannot be read at all: nothing is tracked from it, and it is not actionable.
    pub(crate) fn skip_frame(&mut self) -> FrameOutcome {
        // reads either side of the gap are not consecutive: nothing is corroborated across it
        self.out_streak.clear();
        self.in_streak.clear();
        self.last_outcome = FrameOutcome::Inconclusive;
        self.last_outcome
    }

    /// The tracker's verdict on the most recently observed frame (see [`FrameOutcome`]). The act
    /// path reads this to proceed only on a positively-reconciled frame.
    pub fn last_outcome(&self) -> FrameOutcome {
        self.last_outcome
    }

    /// Invalidate the tracked hand (a bogus deal, or a hole identity that changed out from under it),
    /// keeping the hand counter monotonic so a later genuine deal still gets a fresh id.
    fn drop_hand(&mut self) {
        self.started = false;
        self.hero_cards.clear();
        self.actions.clear();
        self.start_stacks.clear();
        self.last_bet.clear();
        self.committed.clear();
        self.in_hand.clear();
        self.street = 0;
        self.street_max = 0.0;
        self.button = None;
        self.seat_order.clear();
        self.corroborated_out.clear();
        self.out_streak.clear();
        self.in_streak.clear();
        self.frame_conflict = false;
        self.frame_unsettled = false;
        self.tainted = false;
    }

    /// Three-state clean-start reconciliation against the POSTED BLINDS, by button-relative position
    /// (design §8.4; security review R6). A genuine fresh pre-action deal has EXACTLY the small blind
    /// at its seat, the big blind at its seat, and ZERO in front of everyone else; the pot equals
    /// SB+BB (+antes). This rejects a limp/open/straddle (an extra or oversized bet) and a pot where
    /// action already happened — which an "every nonzero bet is some blind, count ≤ 2" check would
    /// wrongly accept (e.g. heads-up `[bb, bb]`).
    ///
    /// `Fresh` ONLY when the pot, blinds and button were read, EVERY seat's dealt-in status is known,
    /// every dealt-in seat's stack+bet were read, ≥2 seats are dealt in, each seat's bet equals its
    /// button-relative expected blind (0 for non-blinds), and the pot check passed. `Inconclusive`
    /// when anything needed is unread OR the tolerance is too coarse to tell the blinds apart. `Fail`
    /// when a bet or the pot is out of tolerance. A `Fresh` carries the resolved blinds and dealt-in
    /// seat count so the caller can refresh the blind anchor (see [`HandTracker::blind_anchor`]).
    fn clean_start_state(&self, f: &FrameState) -> CleanStart {
        let Some(pot) = f.pot else {
            return CleanStart::Inconclusive;
        };
        let tol = self.chip_tol;
        // The button anchors the position check; without it we cannot validate a fresh deal.
        let Some(button) = f.button.as_ref() else {
            return CleanStart::Inconclusive;
        };
        // Classify every seat; collect the dealt-in seats in table order. A seat shown OUT
        // (`in_hand: false`) is accepted only when POSITIVELY out — a read stack of 0 (busted).
        // A folded-but-chipped (or unread-stack) seat means action already happened (a prior fold)
        // or is ambiguous → not a clean pre-action deal (R6 #c).
        let mut dealt: Vec<&SeatFrame> = Vec::new();
        for s in &f.seats {
            match s.in_hand {
                None => return CleanStart::Inconclusive, // dealt-in status must be known
                Some(false) => match s.stack {
                    Some(st) if st <= 0.0 => {} // busted: legitimately out of a fresh deal
                    _ => return CleanStart::Inconclusive, // folded-but-chipped / unread ⇒ not clean
                },
                Some(true) => dealt.push(s),
            }
        }
        let n = dealt.len();
        if n < 2 {
            return CleanStart::Inconclusive; // a real hand has ≥2 dealt-in seats
        }
        // Button-relative blind seats (heads-up: the button IS the small blind).
        let Some(btn) = dealt.iter().position(|s| &s.id == button) else {
            return CleanStart::Inconclusive; // button not among the dealt-in seats
        };
        let (sb_idx, bb_idx) = if n == 2 {
            (btn, (btn + 1) % n)
        } else {
            ((btn + 1) % n, (btn + 2) % n)
        };
        // Resolve the blinds: read when the client displays them; otherwise, when derivation is
        // enabled, the two blind-position bets at a clean pre-action deal ARE the blinds. Derivation
        // makes the per-seat blind-equality check below self-referential for the two blind seats, so
        // the money safety rests on the INDEPENDENT guards that follow: every non-blind seat empty,
        // `sb ≤ bb`, and the independently-read pot equal to `sb + bb (+ antes)`. Without a read blind
        // and without derivation, fail closed.
        let (sb, bb, derived) = match (f.sb, f.bb) {
            (Some(sb), Some(bb)) => (sb, bb, false),
            _ if self.derive_blinds => {
                // The two blind-position bets must be read either way to derive.
                let (Some(rsb), Some(rbb)) = (dealt[sb_idx].bet, dealt[bb_idx].bet) else {
                    return CleanStart::Inconclusive; // a blind seat's bet unread ⇒ cannot derive
                };
                // MULTIWAY (n >= 3): a NON-BLIND dealt-in seat witnesses "no action yet" (the
                // empty-seat guard below), and the independent guards (sb <= bb, distinctness, pot ==
                // sb + bb) validate the derivation. HEADS-UP (n == 2) BOTH dealt-in seats are blinds,
                // so the empty-seat guard is vacuous AND the pot cross-check is vacuous too (ACR's pot
                // is the sum of the in-front bets, so `pot == sb + bb` holds for ANY reading). Nothing
                // internal then separates a fresh `[sb, bb]` from a mid-action `[x, y]` with
                // `x + y == pot` (a limp `[bb, bb]`, a 3-bet `[r, r2]`). The ONLY sound discriminator is
                // an EXTERNAL blind level: the anchor carried from the last validated multiway deal
                // ([`blind_anchor`]). Reconcile the two read blind bets against it; WITHOUT a usable
                // anchor, fail closed (decline, idle) — so an anchor-less derived heads-up start is
                // still declined, exactly as before.
                if n == 2 {
                    let Some((asb, abb)) = self.blind_anchor else {
                        return CleanStart::Inconclusive; // no anchor ⇒ decline (preserve fail-closed)
                    };
                    // The anchor must be a finite, DISTINCT-blind level, or it cannot discriminate a
                    // fresh `[sb, bb]` from a limp `[bb, bb]`.
                    if !(asb.is_finite() && abb.is_finite()) || abb - asb <= tol {
                        return CleanStart::Inconclusive;
                    }
                    // The read heads-up blinds must MATCH the anchored level within tolerance. This is
                    // the external reference that makes the otherwise-circular heads-up derivation
                    // sound:
                    //  - a raise/3-bet `[r, r2]` has the button bet `r >= 2*bb > sb`, so `r != asb` ⇒ declined;
                    //  - a limp `[bb, bb]` has the button bet `== bb > sb == asb` ⇒ declined;
                    //  - a blind level that CHANGED since the anchor (rose with the clock AFTER the last
                    //    multiway deal) does not match ⇒ declined. We never GUESS a new level from the
                    //    ambiguous 2-handed bet pattern; a rise WHILE still multiway is already absorbed
                    //    because the anchor is refreshed on every validated multiway deal.
                    if (rsb - asb).abs() > tol || (rbb - abb).abs() > tol {
                        return CleanStart::Inconclusive;
                    }
                }
                (rsb, rbb, true)
            }
            _ => return CleanStart::Inconclusive, // blinds undisplayed and derivation off
        };
        // The tolerance must sit WELL BELOW the blind scale, or blind-equality is meaningless (a
        // non-blind 0 could read as a blind, or SB as BB). Withhold rather than trust a coarse gate.
        let gap = (bb - sb).abs();
        if !(tol.is_finite() && tol >= 0.0) || tol >= sb || (gap > 0.0 && tol >= gap) {
            return CleanStart::Inconclusive;
        }
        // Structural guard (replaces the external-value position check that derivation makes
        // circular): the small blind cannot exceed the big blind at a clean pre-action deal.
        if sb > bb + tol {
            return CleanStart::Fail;
        }
        // Derived clean start requires DISTINCT blinds (a real small blind is strictly below the big
        // blind). For heads-up this is already enforced by the anchor reconciliation above (the
        // anchor is distinct and the read bets match it); for n>=3 it catches a mis-read where the two
        // blind seats read EQUAL (e.g. the SB mis-read as the BB) — a garble, not a fresh deal. The
        // read-blind path keeps `sb <= bb` (its external blinds catch a limp via the per-seat check
        // below, and some formats post equal forced bets, which must not be rejected).
        if derived && bb - sb <= tol {
            return CleanStart::Fail;
        }
        let mut sum = 0.0;
        for (i, s) in dealt.iter().enumerate() {
            let (Some(_stack), Some(bet)) = (s.stack, s.bet) else {
                return CleanStart::Inconclusive; // a dealt-in seat not fully read
            };
            let expected = if i == sb_idx {
                sb
            } else if i == bb_idx {
                bb
            } else {
                0.0 // every non-blind seat must have nothing in front at a clean start
            };
            if (bet - expected).abs() > tol {
                return CleanStart::Fail; // wrong/extra chips in front ⇒ not a fresh pre-action deal
            }
            sum += bet;
        }
        let ante_total = f.ante.unwrap_or(0.0) * n as f64;
        if (sum + ante_total - pot).abs() <= tol {
            let short_post = derived
                && [sb_idx, bb_idx]
                    .iter()
                    .any(|&i| dealt[i].stack.is_none_or(|s| s <= 0.0));
            CleanStart::Fresh {
                sb,
                bb,
                n,
                derived,
                short_post,
            }
        } else {
            CleanStart::Fail
        }
    }

    /// Reconciliation gate (design §8.6): does the synthesized log's chip accounting agree with the
    /// felt (the independently-read pot and stacks)? This is the money-safety value-add over the C++
    /// prior art: a hand whose synthesized story contradicts the chips on the table is NOT advanced.
    ///
    /// - **Stack invariant:** for each seat read on both sides, the log's implied contribution
    ///   (`committed + last_bet`) must be within tolerance of what left its stack
    ///   (`start_stack − stack_read`).
    /// - **Pot invariant:** the chips that left all dealt-in stacks (plus antes) must be within
    ///   tolerance of the read pot — checked only when the pot and every dealt-in seat's current
    ///   stack are read.
    ///
    /// Returns `true` when the gate did not FAIL (it passed a complete check, or was inconclusive —
    /// the gate never rejects for missing data, design A4). Kept for callers that only need the
    /// pass/withhold decision; [`HandTracker::reconcile_state`] distinguishes pass from inconclusive.
    pub fn reconciles(&self, f: &FrameState) -> bool {
        self.reconcile_state(f) != ReconcileState::Fail
    }

    /// Three-state reconciliation (design §8.6): does the synthesized log's chip accounting agree
    /// with the felt (the independently-read pot and stacks)? The money-safety value-add over the
    /// C++ prior art.
    ///
    /// - **Stack invariant:** for each seat read on both sides, the log's implied contribution
    ///   (`committed + last_bet`) must be within tolerance of what left its stack
    ///   (`start_stack − stack_read`).
    /// - **Pot invariant:** the chips that left all dealt-in stacks (plus antes) must be within
    ///   tolerance of the read pot — checked only when the pot and every dealt-in seat's current
    ///   stack are read.
    ///
    /// PASS-PATH INVARIANT (enumerated — a frame is `Pass` ONLY when EVERY input the verdict rests
    /// on was read AND consistent; any unread ⇒ `Inconclusive`; any contradiction ⇒ `Fail`):
    ///   1. a hand is baselined (`start_stacks` non-empty) — set only by a complete clean start;
    ///   2. the pot was read;
    ///   3. every tracked (dealt-in-at-start) seat's stack invariant (`committed+last_bet ≈
    ///      start−stack`) actually RAN (its stack read, plus its bet while still in hand) and held —
    ///      a seat whose check was SKIPPED for a missing read leaves the frame unverified;
    ///   4. the pot invariant (`Σ(start−stack)+antes ≈ pot`) holds over all tracked seats;
    ///   5. every seat we still track as in-hand had its BET read this frame (attribution complete);
    ///   6. every seat we still track as in-hand had its IN-HAND status read this frame, so a fold is
    ///      observable (a config without an `active` region leaves in_hand always None ⇒ never Pass
    ///      ⇒ acting is disabled for such configs by construction);
    ///   7. the board is well-formed (0/3/4/5 cards) and does not regress to an earlier street than
    ///      the one already advanced to.
    ///
    /// A partial or garbled frame is NEVER a `Pass`. Only a `Pass`/`NewHand` frame is actionable.
    fn reconcile_state(&self, f: &FrameState) -> ReconcileState {
        let tol = self.chip_tol;
        // Stack invariant, over EVERY tracked (dealt-in-at-start) seat. A seat's check runs when its
        // current stack is read AND — for a seat STILL in hand — its current bet is read too (an
        // unread bet leaves `last_bet` stale, so a moved stack would be missing-information, not a
        // contradiction). A FOLDED seat's committed total is final, so it is checked on the stack
        // alone regardless of its bet. A tracked seat whose check could NOT run leaves the frame
        // unverified: `all_tracked_checked` falls false so a SKIPPED check can never reach `Pass`.
        let mut all_tracked_checked = true;
        for (id, &start) in &self.start_stacks {
            let seat = f.seats.iter().find(|s| &s.id == id);
            let in_hand_now = self.in_hand.get(id).copied().unwrap_or(false);
            let bet_read = seat.and_then(|s| s.bet).is_some();
            match seat.and_then(|s| s.stack) {
                Some(stack) if !in_hand_now || bet_read => {
                    let log_c = self.committed.get(id).copied().unwrap_or(0.0)
                        + self.last_bet.get(id).copied().unwrap_or(0.0);
                    if (log_c - (start - stack)).abs() > tol {
                        return ReconcileState::Fail;
                    }
                }
                _ => all_tracked_checked = false, // this tracked seat's invariant could not run
            }
        }
        // Pot invariant, when the pot and every tracked seat's current stack are read.
        let all_stacks_read = self.start_stacks.keys().all(|id| {
            f.seats
                .iter()
                .find(|s| &s.id == id)
                .is_some_and(|s| s.stack.is_some())
        });
        if let Some(pot) = f.pot {
            if all_stacks_read {
                // start_stack is pre-blind (includes the blind), so blinds are already in `sum`;
                // antes are not reflected in `bet`, so add them separately.
                let sum: f64 = self
                    .start_stacks
                    .iter()
                    .map(|(id, &start)| {
                        start
                            - f.seats
                                .iter()
                                .find(|s| &s.id == id)
                                .and_then(|s| s.stack)
                                .unwrap_or(start)
                    })
                    .sum();
                let ante_total = f.ante.unwrap_or(0.0) * self.start_stacks.len() as f64;
                if (sum + ante_total - pot).abs() > tol {
                    return ReconcileState::Fail;
                }
            }
        }
        // Positively reconciled ONLY when every input the verdict rests on was read (see the
        // PASS-PATH INVARIANT above). Any missing read ⇒ inconclusive (never actionable).
        let tracked_inhand = || {
            f.seats
                .iter()
                .filter(|s| self.in_hand.get(&s.id).copied().unwrap_or(false))
        };
        let all_inhand_bets_read = tracked_inhand().all(|s| s.bet.is_some());
        // Every still-in-hand seat's fold status must be observable this frame.
        let inhand_status_known = tracked_inhand().all(|s| s.in_hand.is_some());
        // Board well-formed and not regressed to an earlier street than the one already advanced to.
        let board_ok = matches!(f.board.len(), 0 | 3 | 4 | 5) && street_of(&f.board) >= self.street;
        let have_tracked = !self.start_stacks.is_empty();
        if have_tracked
            && f.pot.is_some()
            && all_stacks_read
            && all_tracked_checked
            && all_inhand_bets_read
            && inhand_status_known
            && board_ok
        {
            ReconcileState::Pass
        } else {
            ReconcileState::Inconclusive
        }
    }

    /// Seat ids in play order starting at the first-to-act for `street`, so several deltas in one
    /// sparse-poll frame land in play order. Convention (design §8.4): increasing seat index is the
    /// direction of play; SB = button+1, and preflop's first actor is button+3 (UTG), the SB first
    /// postflop. Falls back to seat 0 when the button is unread.
    fn visiting_order(&self, street: u8) -> Vec<String> {
        let n = self.seat_order.len();
        if n == 0 {
            return vec![];
        }
        let button_idx = self
            .button
            .as_ref()
            .and_then(|b| self.seat_order.iter().position(|id| id == b))
            .unwrap_or(0);
        let offset = if street == 0 { 3 } else { 1 };
        let first = (button_idx + offset) % n;
        (0..n)
            .map(|k| self.seat_order[(first + k) % n].clone())
            .collect()
    }

    /// Attribute this frame's per-seat deltas to actions (design §8.4): close out a completed street
    /// (check-around), then walk seats clockwise from first-to-act attributing fold/bet/raise/call.
    fn attribute(&mut self, f: &FrameState) {
        // Fold corroboration (Finding 1), hardened. Undo a PROVISIONAL phantom fold before it reaches
        // a reconciled log, but NEVER silently flip a genuine one — and never on the strength of ONE
        // in-read, which is as untrustworthy as the lone out-read that forged the fold. For a seat
        // tracked OUT with a recorded Fold this hand:
        //   • a confident `Some(true)` is a candidate REVERSAL only when the fold is both (a)
        //     PROVISIONAL (never confirmed out on a Pass frame) and (b) on THIS FRAME's street. It is
        //     DISPUTED, not committed: count consecutive in-reads in `in_streak` and reverse (drop the
        //     Fold, restore `in_hand`) only at `FOLD_CONFIRM_FRAMES`. The seat stays OUT while disputed,
        //     so a frame that reconciles mid-dispute is still withheld — symmetric to out-read
        //     confirmation. Same vs cross street is judged against the frame's board, not `self.street`
        //     (not yet advanced for a pending close), so an in-read on a later-street board is cross.
        //   • a PROVISIONAL fold contradicted by an in-read on a DIFFERENT street TAINTS the hand: we
        //     can no longer trust which street it folded on, so the whole hand is non-actionable until
        //     the next clean deal (the stale fold must never corroborate into an actionable log).
        //   • a CORROBORATED fold read back in is just a misread of a trusted fold: a vision CONFLICT,
        //     no taint. Either conflict leaves the log untouched and flags the frame non-actionable
        //     (`observe_inner` rolls it back to Inconclusive).
        //   • a `Some(false)`/`None` read ends/pauses a dispute (reset `in_streak`); the Fold stands.
        // Running before the street-close keeps a same-street commit out of a check-around it precedes.
        // A seat out for a non-fold reason (busted / sit-out) has no Fold, so it no-ops.
        for s in &f.seats {
            if self.in_hand.get(&s.id).copied().unwrap_or(false) {
                continue; // already in the hand ⇒ nothing to resurrect
            }
            let Some(pos) = self
                .actions
                .iter()
                .position(|a| a.player == s.id && a.kind == ActKind::Fold)
            else {
                continue; // no fold this hand ⇒ nothing to dispute
            };
            if s.in_hand != Some(true) {
                self.in_streak.insert(s.id.clone(), 0); // out or unread ⇒ dispute ends/pauses
                continue;
            }
            let provisional = !self.corroborated_out.contains(&s.id);
            // Decide same-vs-cross street against THIS frame's board, not the stale `self.street`
            // (which has not advanced for the pending street-close yet): an in-read on a frame whose
            // board already shows a later street is cross-street, even before the close runs.
            let same_street = self.actions[pos].street == street_of(&f.board);
            if !(provisional && same_street) {
                // A PROVISIONAL fold contradicted by a confident in-read on a DIFFERENT street can no
                // longer be trusted at its recorded street (the real fold may be here or there, with a
                // missing action either way) ⇒ TAINT the hand: non-actionable until the next clean
                // deal, so the stale fold can never corroborate into an actionable log. A CORROBORATED
                // fold is trusted; a lone in-read over it is just a misread. Either way this frame is an
                // unresolvable vision conflict ⇒ withhold (rolled back to Inconclusive).
                if provisional {
                    self.tainted = true;
                }
                self.frame_conflict = true;
                self.in_streak.insert(s.id.clone(), 0);
                continue;
            }
            let n = self.in_streak.get(&s.id).copied().unwrap_or(0) + 1;
            self.in_streak.insert(s.id.clone(), n);
            self.frame_unsettled = true; // reversal not yet trusted ⇒ withhold this frame
            if n >= FOLD_CONFIRM_FRAMES {
                self.actions.remove(pos);
                self.in_hand.insert(s.id.clone(), true);
                self.in_streak.insert(s.id.clone(), 0);
            }
        }

        // A community card appeared: close out the completed street, then reset the per-street
        // baselines before attributing this frame.
        let new_street = street_of(&f.board);
        if new_street > self.street {
            // Nobody bet the completed street ⇒ every still-in seat checked (emit clockwise from
            // that street's first actor). Preflop is never a check-around (the blinds are forced),
            // so only a completed POSTFLOP street qualifies.
            if self.street >= 1 && self.street_max <= 0.0 {
                let completed = self.street;
                for id in self.visiting_order(completed) {
                    if self.in_hand.get(&id).copied().unwrap_or(false) {
                        self.actions.push(SynthAction {
                            player: id,
                            street: completed,
                            kind: ActKind::Check,
                            to: None,
                            left: None,
                        });
                    }
                }
            }
            // Move the completed street's bets into each seat's running committed total, then clear
            // the per-street baselines for the new street.
            for (id, bet) in self.last_bet.iter() {
                *self.committed.entry(id.clone()).or_insert(0.0) += *bet;
            }
            for v in self.last_bet.values_mut() {
                *v = 0.0;
            }
            self.street_max = 0.0;
            self.street = new_street;
        }

        // Walk seats clockwise from first-to-act so several changes in one frame land in play order.
        for id in self.visiting_order(self.street) {
            let Some(s) = f.seats.iter().find(|s| s.id == id) else {
                continue;
            };
            let was_in = self.in_hand.get(&id).copied().unwrap_or(false);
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
            // Attribute a bet ONLY to a seat the tracker holds IN (`was_in`): a seat tracked OUT —
            // folded, or mid-reversal-dispute — must not get a bet even if this frame reads it back
            // in, or the log would show a Fold followed by a bet by the same player (a contradiction
            // the chip gate can mask). Once a reversal commits, `in_hand` is restored before this walk,
            // so `was_in` is true and the bet is attributed on the commit frame.
            let still_in = was_in && s.in_hand.unwrap_or(true);
            // out of the hand, or an unread bet → no bet attribution (never a fabricated `to`).
            let Some(cur) = s.bet.filter(|_| still_in) else {
                continue;
            };
            let last = self.last_bet.get(&id).copied().unwrap_or(0.0);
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
        let chip_tol = self.chip_tol;
        let derive_blinds = self.derive_blinds;
        *self = HandTracker {
            chip_tol,
            derive_blinds,
            ..HandTracker::default()
        };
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

    /// The tracked hand's `(sb, bb)`, or `None` when no hand is tracked or the level is not known.
    pub fn blinds(&self) -> Option<(f64, f64)> {
        self.hand_blinds.filter(|_| self.started)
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

    /// A clean new deal: board empty, a COMPLETE two-card hero hole read, the big blind read, and no
    /// pre-deal voluntary action.
    fn is_new_hand(&self, f: &FrameState) -> bool {
        if !f.board.is_empty() {
            return false; // a clean start has an empty board
        }
        // Require a COMPLETE two-card hole read before a hole change can signal a new deal: a
        // partial (or spurious >2) read is not a reliable deal signal (security review).
        if f.hole.len() != 2 {
            return false;
        }
        // The big blind anchors the clean-start guards. It is normally read; when the client never
        // displays it AND blind derivation is enabled, use a provisional big blind = the largest bet
        // in front (the presumed BB at a fresh deal) for the cheap first-cut guards below. The exact
        // validation (exactly two blind seats, every other seat empty, pot == sb+bb, sb ≤ bb) lives
        // in `clean_start_state`, the money-safe gate. Without a read bb and without derivation, fail
        // closed (start no hand) rather than guess.
        let Some(bb) = f.bb.or_else(|| {
            self.derive_blinds
                .then(|| f.seats.iter().filter_map(|s| s.bet).fold(0.0_f64, f64::max))
        }) else {
            return false;
        };
        // Primary: the hero's hole cards differ from the tracked hand. Secondary: the board reset
        // to empty after we had reached a later street (board only grows within a hand).
        let primary = f.hole != self.hero_cards;
        let secondary = self.started && self.street >= 1;
        if !primary && !secondary {
            return false;
        }
        // A clean start also means no voluntary action yet: no seat has put in MORE than the big
        // blind. We'd otherwise join mid-hand and invent a history.
        for s in &f.seats {
            if let Some(bet) = s.bet {
                if bet > bb {
                    return false;
                }
            }
        }
        // Secondary (board-reset) guard: a genuine fresh deal has only the blinds+antes in the pot.
        // When the pot was read and clearly exceeds that, an empty board is a transient board
        // misread mid-hand, not a new deal. (The exact forced-pot reconciliation in
        // `clean_start_reconciles` now guards BOTH signals; this upper bound stays as a cheap first
        // cut on the board-reset path.)
        if secondary && !primary {
            if let Some(pot) = f.pot {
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
        self.committed.clear();
        self.in_hand.clear();
        self.street_max = 0.0;
        self.street = 0;
        self.button = f.button.clone();
        self.seat_order = f.seats.iter().map(|s| s.id.clone()).collect();
        self.corroborated_out.clear();
        self.out_streak.clear();
        self.in_streak.clear();
        self.frame_conflict = false;
        self.frame_unsettled = false;
        self.tainted = false;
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

/// Street index from the number of community cards: 0-2 → preflop, 3 → flop, 4 → turn, 5+ → river.
fn street_of(board: &[String]) -> u8 {
    match board.len() {
        0..=2 => 0,
        3 => 1,
        4 => 2,
        _ => 3,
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

    fn a(
        player: &str,
        street: u8,
        kind: ActKind,
        to: Option<f64>,
        left: Option<f64>,
    ) -> SynthAction {
        SynthAction {
            player: player.into(),
            street,
            kind,
            to,
            left,
        }
    }

    /// a frame mid-hand (hole unchanged so it is not a new deal) with the given board + seats.
    fn board_frame(board: &[&str], seats: Vec<SeatFrame>) -> FrameState {
        FrameState {
            seats,
            board: board.iter().map(|s| s.to_string()).collect(),
            hole: vec!["Ah".into(), "Kd".into()],
            pot: None,
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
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
        // heads-up after seat "3" busted: button "1" posts the SB, seat "2" the BB; seat "3" is out
        // (stack 0 → positively busted). A blind-consistent, positively-reconciled heads-up deal.
        let f = FrameState {
            seats: vec![
                seat("1", Some(195.0), Some(5.0), Some(true)), // button = SB
                seat("2", Some(90.0), Some(10.0), Some(true)), // BB
                seat("3", Some(0.0), Some(0.0), Some(false)),  // busted, out
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(15.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(t.observe(&f), FrameOutcome::NewHand);
        assert_eq!(t.start_stack("3"), None); // no pre-blind for a seat not in the hand
        assert_eq!(t.start_stack("1"), Some(200.0)); // 195 + 5 SB
        assert_eq!(t.start_stack("2"), Some(100.0)); // 90 + 10 BB
    }

    #[test]
    fn new_hand_requires_two_hole_cards() {
        let mut t = HandTracker::default();
        // a one-card (partial) hole read is NOT a new deal, even on an empty board with bb read.
        assert_eq!(t.observe(&clean_preflop(&["Ah"])), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None);
        // a complete two-card hole starts the hand.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        assert_eq!(t.hand_id(), Some("1".into()));
    }

    #[test]
    fn new_hand_requires_bb_read() {
        let mut t = HandTracker::default();
        let mut f = clean_preflop(&["Ah", "Kd"]);
        f.bb = None; // bb unread ⇒ cannot anchor the clean-start guards ⇒ no hand
        assert_eq!(t.observe(&f), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None);
        f.bb = Some(10.0);
        assert_eq!(t.observe(&f), FrameOutcome::NewHand);
        assert_eq!(t.hand_id(), Some("1".into()));
    }

    /// a clean preflop frame with the blinds NOT displayed (sb/bb unread) — the ACR-spin case.
    fn clean_preflop_no_blind_display(hole: &[&str]) -> FrameState {
        let mut f = clean_preflop(hole);
        f.sb = None;
        f.bb = None;
        f
    }

    #[test]
    fn derives_blinds_from_clean_start_bets_when_undisplayed() {
        // The client never shows the blinds (sb/bb unread). With derivation on, the two nonzero
        // bets at a clean deal ARE the blinds (SB=5 at button+1, BB=10 at button+2, others 0), and
        // the independently-read pot (15) validates them — so the hand starts.
        let mut t = HandTracker::default().derive_blinds_from_bets(true);
        let f = clean_preflop_no_blind_display(&["Ah", "Kd"]);
        assert_eq!(t.observe(&f), FrameOutcome::NewHand);
        assert_eq!(t.hand_id(), Some("1".into()));
        // pre-blind stacks still captured (stack + the blind in front).
        assert_eq!(t.start_stack("1"), Some(200.0)); // button, no blind
        assert_eq!(t.start_stack("2"), Some(100.0)); // 95 + 5 SB
        assert_eq!(t.start_stack("3"), Some(100.0)); // 90 + 10 BB
    }

    #[test]
    fn derive_flag_off_keeps_requiring_a_blind_read() {
        // The SAME unread-blind frame must NOT start a hand with a default tracker: derivation is
        // strictly opt-in, so the existing fail-closed-to-a-blind-read behaviour is preserved.
        let mut t = HandTracker::default();
        let f = clean_preflop_no_blind_display(&["Ah", "Kd"]);
        assert_eq!(t.observe(&f), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None);
    }

    #[test]
    fn derived_blinds_fail_when_pot_disagrees() {
        // Derivation makes the per-seat blind check self-referential, so the independently-read pot
        // is the real guard: a pot that does not equal the derived sb+bb drops the deal (the bets
        // were mis-read, or this is not a clean pre-action frame).
        let mut t = HandTracker::default().derive_blinds_from_bets(true);
        let mut f = clean_preflop_no_blind_display(&["Ah", "Kd"]);
        f.pot = Some(20.0); // ≠ 5 + 10
        assert_eq!(t.observe(&f), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None);
        // positive control: the SAME frame with a blind-consistent pot DOES start — so the drop
        // above is the pot cross-check biting, not merely the absent blind display.
        f.pot = Some(15.0);
        assert_eq!(t.observe(&f), FrameOutcome::NewHand);
    }

    #[test]
    fn derived_blinds_reject_reversed_order() {
        // The sb ≤ bb structural guard replaces the external-value position check that derivation
        // makes circular: a frame where the small-blind seat has MORE in front than the big-blind
        // seat is not a clean deal, even though the pot (10+5=15) would otherwise match.
        let mut t = HandTracker::default().derive_blinds_from_bets(true);
        let mut f = clean_preflop_no_blind_display(&["Ah", "Kd"]);
        f.seats[1].bet = Some(10.0); // SB seat (button+1) over the BB seat
        f.seats[2].bet = Some(5.0);
        assert_eq!(t.observe(&f), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None);
        // positive control: the normal order (SB ≤ BB) with the same pot DOES start.
        f.seats[1].bet = Some(5.0);
        f.seats[2].bet = Some(10.0);
        assert_eq!(t.observe(&f), FrameOutcome::NewHand);
    }

    #[test]
    fn derived_heads_up_start_is_declined_without_an_anchor() {
        // Heads-up (2 dealt-in seats) BOTH seats are blinds, so the empty-seat guard is vacuous AND
        // the pot == sum(bets) cross-check is vacuous — a mid-action frame (a limp [10,10], or a
        // distinct 3-bet / limp-raise like [10,30] or [30,90] whose pot matches) is indistinguishable
        // from a fresh deal without an external blind anchor. So a DERIVED heads-up clean start is
        // declined (Inconclusive, idle) regardless of the bets, including a would-be-legit [5,10]. A
        // READ-blind heads-up deal still starts (see busted_seat_has_no_start_stack) — its blinds are
        // external.
        let hu = |sb_bet: f64, bb_bet: f64, pot: f64| FrameState {
            seats: vec![
                seat("1", Some(200.0 - sb_bet), Some(sb_bet), Some(true)), // button = SB
                seat("2", Some(200.0 - bb_bet), Some(bb_bet), Some(true)), // BB
                seat("3", Some(0.0), Some(0.0), Some(false)),              // busted, out
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(pot),
            button: Some("1".into()),
            sb: None,
            bb: None,
            ante: None,
        };
        for (s, b, p) in [
            (5.0, 10.0, 15.0),   // would-be-legit blinds
            (10.0, 10.0, 20.0),  // limp (SB completed to the BB)
            (10.0, 30.0, 40.0),  // distinct mid-action (security review)
            (30.0, 90.0, 120.0), // distinct mid-action (security review)
        ] {
            let mut t = HandTracker::default().derive_blinds_from_bets(true);
            assert_eq!(
                t.observe(&hu(s, b, p)),
                FrameOutcome::Inconclusive,
                "derived heads-up [{s}, {b}] pot {p} must be declined (no anchor)"
            );
            assert_eq!(t.hand_id(), None);
        }
    }

    #[test]
    fn derived_three_max_rejects_equal_blind_bets() {
        // With a non-blind witness (n>=3) the derived path runs. A mis-read where the two blind seats
        // read EQUAL (here the SB mis-read as the BB) is a garble, not a fresh deal — the distinctness
        // guard rejects it even though the button witnesses "no action" and the pot matches.
        let mut t = HandTracker::default().derive_blinds_from_bets(true);
        let f = FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)), // button, empty (witness)
                seat("2", Some(90.0), Some(10.0), Some(true)), // SB seat mis-read as 10
                seat("3", Some(90.0), Some(10.0), Some(true)), // BB seat 10
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(20.0),
            button: Some("1".into()),
            sb: None,
            bb: None,
            ante: None,
        };
        assert_eq!(t.observe(&f), FrameOutcome::NoHand); // distinctness => Fail => drop => NoHand
        assert_eq!(t.hand_id(), None);
    }

    /// a clean 3-max preflop with the blinds UNDISPLAYED (derived from bets): button "1" empty
    /// (the non-blind witness), SB `sb` at button+1 (seat "2"), BB `bb` at button+2 (seat "3").
    fn three_max_derived(hole: &[&str], sb: f64, bb: f64) -> FrameState {
        FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)), // button, empty witness
                seat("2", Some(200.0 - sb), Some(sb), Some(true)), // SB
                seat("3", Some(200.0 - bb), Some(bb), Some(true)), // BB
            ],
            board: vec![],
            hole: hole.iter().map(|s| s.to_string()).collect(),
            pot: Some(sb + bb),
            button: Some("1".into()),
            sb: None,
            bb: None,
            ante: None,
        }
    }

    /// a clean HEADS-UP preflop with the blinds UNDISPLAYED (derived): seat "3" busted (out),
    /// button "1" posts the small blind `sb`, seat "2" the big blind `bb`.
    fn heads_up_derived(hole: &[&str], sb: f64, bb: f64) -> FrameState {
        FrameState {
            seats: vec![
                seat("1", Some(200.0 - sb), Some(sb), Some(true)), // button = SB
                seat("2", Some(200.0 - bb), Some(bb), Some(true)), // BB
                seat("3", Some(0.0), Some(0.0), Some(false)),      // busted, out
            ],
            board: vec![],
            hole: hole.iter().map(|s| s.to_string()).collect(),
            pot: Some(sb + bb),
            button: Some("1".into()),
            sb: None,
            bb: None,
            ante: None,
        }
    }

    #[test]
    fn derived_heads_up_starts_with_a_carried_anchor() {
        // Establish the blind level 3-handed (the non-blind button witnesses "no action"), which sets
        // the carried anchor. When the table collapses to heads-up at the SAME level, the two blind
        // bets reconcile against that anchor, so the derived heads-up deal starts — the external
        // reference the 2-handed frame otherwise lacks.
        let mut t = HandTracker::default().derive_blinds_from_bets(true);
        assert_eq!(
            t.observe(&three_max_derived(&["Ah", "Kd"], 5.0, 10.0)),
            FrameOutcome::NewHand
        );
        // seat "3" busts → heads-up at the same 5/10 level, new cards.
        assert_eq!(
            t.observe(&heads_up_derived(&["7c", "7d"], 5.0, 10.0)),
            FrameOutcome::NewHand
        );
        assert_eq!(t.hand_id(), Some("2".into()));
        assert_eq!(t.start_stack("1"), Some(200.0)); // button = SB: 195 + 5
        assert_eq!(t.start_stack("2"), Some(200.0)); // BB: 190 + 10
        assert_eq!(t.start_stack("3"), None); // busted, not in the hand
    }

    #[test]
    fn derived_heads_up_without_an_anchor_still_declines() {
        // No prior multiway deal ⇒ no anchor ⇒ the existing fail-closed behaviour is preserved: a
        // derived heads-up clean start is declined (idle), even a would-be-legit 5/10. (This mirrors
        // `derived_heads_up_start_is_declined_without_an_anchor`, as a direct guard on the new path.)
        let mut t = HandTracker::default().derive_blinds_from_bets(true);
        assert_eq!(
            t.observe(&heads_up_derived(&["7c", "7d"], 5.0, 10.0)),
            FrameOutcome::Inconclusive
        );
        assert_eq!(t.hand_id(), None);
    }

    #[test]
    fn derived_heads_up_rejects_bets_that_mismatch_the_anchor() {
        // With a 5/10 anchor carried from a multiway deal, a heads-up frame whose blind bets do NOT
        // match that level is declined (idle): a limp [10,10], a 3-bet [10,30], a mis-scale [5,15], or
        // a would-be level change [20,40] we refuse to guess. The anchor is a real discriminator, not
        // a blanket "any heads-up starts once an anchor exists".
        for (sb, bb) in [(10.0, 10.0), (10.0, 30.0), (5.0, 15.0), (20.0, 40.0)] {
            let mut t = HandTracker::default().derive_blinds_from_bets(true);
            assert_eq!(
                t.observe(&three_max_derived(&["Ah", "Kd"], 5.0, 10.0)),
                FrameOutcome::NewHand
            );
            assert_eq!(
                t.observe(&heads_up_derived(&["7c", "7d"], sb, bb)),
                FrameOutcome::Inconclusive,
                "heads-up [{sb}, {bb}] must not reconcile against a 5/10 anchor"
            );
            assert_eq!(t.hand_id(), None);
        }
    }

    #[test]
    fn blind_level_change_between_deals_is_handled() {
        // The anchor REFRESHES on every validated multiway deal, so it tracks the tournament clock. A
        // level that rises while still 3-handed is absorbed; the heads-up deal then reconciles against
        // the CURRENT level, and a STALE level is rejected.
        let mut t = HandTracker::default().derive_blinds_from_bets(true);
        // level 1: 5/10 three-handed ⇒ anchor 5/10.
        assert_eq!(
            t.observe(&three_max_derived(&["Ah", "Kd"], 5.0, 10.0)),
            FrameOutcome::NewHand
        );
        // level 2: blinds rose to 10/20 while STILL three-handed ⇒ anchor refreshes to 10/20.
        assert_eq!(
            t.observe(&three_max_derived(&["2c", "2d"], 10.0, 20.0)),
            FrameOutcome::NewHand
        );
        // collapse to heads-up at the CURRENT 10/20 level ⇒ reconciles against the refreshed anchor.
        assert_eq!(
            t.observe(&heads_up_derived(&["9h", "9s"], 10.0, 20.0)),
            FrameOutcome::NewHand
        );
        assert_eq!(t.hand_id(), Some("3".into()));
        // a heads-up deal at the STALE 5/10 level is NOT accepted against the 10/20 anchor (and the
        // successful heads-up deal above did not overwrite the anchor down to its own level).
        assert_eq!(
            t.observe(&heads_up_derived(&["Js", "Jd"], 5.0, 10.0)),
            FrameOutcome::Inconclusive
        );
        assert_eq!(t.hand_id(), None);
    }

    #[test]
    fn phantom_fold_on_an_inconclusive_frame_does_not_leak_into_a_later_reconciled_log() {
        // Security review Finding 1: a transient in_hand true→false misread (phantom fold) recorded
        // on a frame that does NOT positively reconcile must be rolled back, not left in the tracked
        // state. A fold is chip-NEUTRAL, so chip-conservation on a later Pass frame cannot catch it —
        // the ONLY defence is that an Inconclusive frame withholds (rolls back) its attribution.
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        // F1: still pre-action. Seat 2's stack is unread (→ Inconclusive) and seat 3's in_hand
        // misreads false (a phantom fold). This frame must not mutate the tracked log.
        let f1 = FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", None, Some(5.0), Some(true)),
                seat("3", Some(90.0), Some(10.0), Some(false)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(15.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(t.observe(&f1), FrameOutcome::Inconclusive);
        // F2: a fully-read frame reads seat 3 back in — 1st in-read, opens the dispute, withheld; the
        // provisional phantom fold is NOT yet reversed (one in-read is untrusted).
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Inconclusive
        );
        // F3: 2nd consecutive in-read confirms the reversal; the log is now clean, frame still withheld.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Inconclusive
        );
        assert!(t.actions().is_empty());
        // F4: seat 3 stays confidently in ⇒ the frame is actionable, and the fabricated fold never
        // reached a Reconciled log.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Reconciled
        );
        assert!(
            t.actions().is_empty(),
            "phantom fold from an Inconclusive frame leaked into a reconciled log: {:?}",
            t.actions()
        );
    }

    #[test]
    fn a_confident_resurrection_removes_a_provisional_phantom_fold() {
        // A PROVISIONAL phantom fold — recorded on a non-reconciled (Inconclusive) frame, never
        // confirmed by the felt — that later reads CONFIDENTLY back in on the same street is dropped
        // and the seat restored. (A fold confirmed on a Pass frame is corroborated and is NOT
        // reversible — see a_corroborated_fold_is_not_reversed_by_a_single_misread.)
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );

        // seat "2" mis-reads folded on a frame that does NOT reconcile (seat 1's stack unread ⇒
        // Inconclusive) ⇒ the fold is provisional.
        let mut folded = clean_preflop(&["Ah", "Kd"]);
        folded.seats[0].stack = None;
        folded.seats[1].in_hand = Some(false);
        assert_eq!(t.observe(&folded), FrameOutcome::Inconclusive);
        assert!(
            t.actions()
                .iter()
                .any(|a| a.player == "2" && a.kind == ActKind::Fold),
            "precondition: a provisional Fold for seat 2, got {:?}",
            t.actions()
        );

        // seat "2" reads confidently back in: 1st in-read opens the dispute but does NOT yet reverse
        // (a lone in-read is untrusted); the frame is withheld and the Fold still stands.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Inconclusive
        );
        assert!(
            t.actions()
                .iter()
                .any(|a| a.player == "2" && a.kind == ActKind::Fold),
            "a single in-read must not reverse the fold yet: {:?}",
            t.actions()
        );
        // 2nd consecutive confident in-read confirms the reversal: the provisional fold is removed.
        // The committing frame is still withheld (Inconclusive) until the return settles.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Inconclusive
        );
        assert!(
            !t.actions()
                .iter()
                .any(|a| a.player == "2" && a.kind == ActKind::Fold),
            "the provisional phantom fold for seat 2 was not removed after 2 confident in-reads: {:?}",
            t.actions()
        );
    }

    #[test]
    fn an_unread_in_hand_does_not_un_fold_a_real_fold() {
        // A fold is reversed ONLY by a confident Some(true). An unread None is not evidence the seat
        // is back in — the recorded fold stays.
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );

        let mut folded = clean_preflop(&["Ah", "Kd"]);
        folded.seats[1].in_hand = Some(false);
        t.observe(&folded);
        assert!(t
            .actions()
            .iter()
            .any(|a| a.player == "2" && a.kind == ActKind::Fold));

        // seat "2" in_hand unread → the fold must remain
        let mut unread = clean_preflop(&["Ah", "Kd"]);
        unread.seats[1].in_hand = None;
        t.observe(&unread);
        assert!(
            t.actions()
                .iter()
                .any(|a| a.player == "2" && a.kind == ActKind::Fold),
            "an unread in_hand must not un-fold a real fold: {:?}",
            t.actions()
        );
    }

    #[test]
    fn a_real_fold_with_no_resurrection_stays() {
        // A genuine fold (the seat stays out) is recorded exactly once — never duplicated, never
        // dropped. Guards the resurrection branch against regressing normal fold recording.
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );

        let mut folded = clean_preflop(&["Ah", "Kd"]);
        folded.seats[1].in_hand = Some(false);
        t.observe(&folded);
        t.observe(&folded); // still out on a later frame
        assert_eq!(
            t.actions()
                .iter()
                .filter(|a| a.player == "2" && a.kind == ActKind::Fold)
                .count(),
            1,
            "a real fold should be recorded exactly once: {:?}",
            t.actions()
        );
    }

    #[test]
    fn a_single_frame_phantom_fold_is_not_actionable() {
        // A fold is chip-invisible, so a single `in_hand` misread to Some(false) sails through the
        // chip gate (the frame would otherwise Pass). It must NOT reach a Reconciled (actionable)
        // frame until confirmed over N consecutive confident out-reads: a lone phantom fold ⇒
        // Inconclusive (withheld), reversible next frame.
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        // seat 2 misreads folded on an otherwise-perfect frame (chips reconcile as Pass).
        let mut phantom = clean_preflop(&["Ah", "Kd"]);
        phantom.seats[1].in_hand = Some(false);
        assert_eq!(t.observe(&phantom), FrameOutcome::Inconclusive);
        // 1st in-read opens the reversal dispute — withheld, fold NOT yet dropped (untrusted lone read).
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Inconclusive
        );
        assert!(
            t.actions().iter().any(|a| a.kind == ActKind::Fold),
            "a single in-read must not reverse the phantom fold yet: {:?}",
            t.actions()
        );
        // 2nd consecutive in-read confirms the reversal ⇒ still non-actionable, fold now gone.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Inconclusive
        );
        assert!(t.actions().is_empty());
        // once the seat stays confidently in, the frame is actionable again with a clean log.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Reconciled
        );
        assert!(t.actions().is_empty());
    }

    #[test]
    fn an_in_read_on_a_withheld_frame_breaks_the_out_streak() {
        // Finding 1 (review): a confident `Some(true)` read is evidence the seat is IN even on a frame
        // that is then withheld (chip Fail / vision conflict) and rolled back. It must reset the
        // fold-confirmation streak, so an out / in-then-withheld / out sequence does NOT corroborate a
        // fold over two out-reads that straddle an in-read.
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        // Frame A: seat 2 reads out on a Pass frame ⇒ provisional fold, streak 1.
        assert_eq!(
            t.observe(&preflop_pot(
                vec![
                    seat("1", Some(200.0), Some(0.0), Some(true)),
                    seat("2", Some(95.0), Some(5.0), Some(false)),
                    seat("3", Some(90.0), Some(10.0), Some(true)),
                ],
                Some(15.0),
            )),
            FrameOutcome::Inconclusive
        );
        // Frame B: seat 2 reads back IN, but seat 1's stack contradicts ⇒ the frame FAILS reconcile and
        // is rolled back. The in-read must still break seat 2's streak.
        assert_eq!(
            t.observe(&preflop_pot(
                vec![
                    seat("1", Some(100.0), Some(0.0), Some(true)), // impossible: 100 gone, 0 in front
                    seat("2", Some(95.0), Some(5.0), Some(true)),
                    seat("3", Some(90.0), Some(10.0), Some(true)),
                ],
                Some(15.0),
            )),
            FrameOutcome::Failed
        );
        // Frame C: seat 2 reads out again on a Pass frame ⇒ streak back to 1, NOT 2 ⇒ still unconfirmed.
        assert_eq!(
            t.observe(&preflop_pot(
                vec![
                    seat("1", Some(200.0), Some(0.0), Some(true)),
                    seat("2", Some(95.0), Some(5.0), Some(false)),
                    seat("3", Some(90.0), Some(10.0), Some(true)),
                ],
                Some(15.0),
            )),
            FrameOutcome::Inconclusive
        );
    }

    #[test]
    fn inconclusive_out_reads_do_not_lock_in_a_fold() {
        // Finding 3 (review): a fold is confirmed only by positively-reconciled (Pass) out-reads.
        // Out-reads on non-reconciled (Inconclusive) frames must NOT corroborate — otherwise a phantom
        // fold seen only on pot-unread frames becomes irreversible, and a later confident in-read is
        // treated as a conflict instead of cleanly reversing it.
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        let potless_out = || FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(90.0), Some(10.0), Some(false)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: None, // unread ⇒ Inconclusive
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(t.observe(&potless_out()), FrameOutcome::Inconclusive);
        assert_eq!(t.observe(&potless_out()), FrameOutcome::Inconclusive);
        // seat 3 reads confidently back IN on complete frames: the phantom fold is still PROVISIONAL
        // (the two Inconclusive out-reads never confirmed it), so it is cleanly reversed — not locked
        // in as a conflict — once two consecutive in-reads confirm the return.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Inconclusive
        );
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Inconclusive
        );
        assert!(
            !t.actions()
                .iter()
                .any(|a| a.player == "3" && a.kind == ActKind::Fold),
            "an Inconclusive-only phantom fold was locked in instead of reversed: {:?}",
            t.actions()
        );
        // the next confident in-read is actionable with a clean log.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Reconciled
        );
        assert!(t.actions().is_empty());
    }

    #[test]
    fn a_corroborated_fold_is_not_reversed_by_a_single_misread() {
        // C1 (adversarial review): a genuine fold CONFIRMED on a positively-reconciled (Pass) frame is
        // permanent. A later one-frame in_hand misread to Some(true) must NOT drop it — doing so hands
        // the engine a vanished fold on a Reconciled frame, then re-stamps the fold on the WRONG street
        // when the seat reads out again. The contradiction is withheld (Inconclusive); the log is left
        // intact at the ORIGINAL street.
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        let folded = |in2: Option<bool>| FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), in2),
                seat("3", Some(90.0), Some(10.0), Some(true)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(15.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        // Frame A1: seat 2 folds preflop. The fold is recorded but not yet confirmed (1 of
        // FOLD_CONFIRM_FRAMES out-reads) ⇒ withheld (Inconclusive).
        assert_eq!(t.observe(&folded(Some(false))), FrameOutcome::Inconclusive);
        assert_eq!(t.actions(), &[a("2", 0, ActKind::Fold, None, None)]);
        // Frame A2: a 2nd consecutive confident out-read confirms the fold ⇒ corroborated ⇒ Reconciled.
        assert_eq!(t.observe(&folded(Some(false))), FrameOutcome::Reconciled);
        assert_eq!(
            t.actions(),
            &[a("2", 0, ActKind::Fold, None, None)],
            "precondition: a corroborated preflop fold for seat 2"
        );
        // Frame B: seat 2 misreads back in ⇒ conflict with the corroborated fold ⇒ withheld
        // (Inconclusive), fold untouched.
        assert_eq!(t.observe(&folded(Some(true))), FrameOutcome::Inconclusive);
        assert_eq!(t.actions(), &[a("2", 0, ActKind::Fold, None, None)]);
        // Frame C: seat 2 reads out again ⇒ Reconciled, STILL exactly one fold AT STREET 0 (no
        // wrong-street re-fold).
        assert_eq!(t.observe(&folded(Some(false))), FrameOutcome::Reconciled);
        assert_eq!(t.actions(), &[a("2", 0, ActKind::Fold, None, None)]);
    }

    #[test]
    fn a_skipped_frame_breaks_fold_corroboration() {
        // out / a frame that could not be read (it may have shown the seat in) / out: the two
        // out-reads are not consecutive, so they must not confirm the fold.
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        let folded = || {
            let mut f = clean_preflop(&["Ah", "Kd"]);
            f.seats[1].in_hand = Some(false);
            f
        };
        assert_eq!(t.observe(&folded()), FrameOutcome::Inconclusive);
        assert_eq!(t.skip_frame(), FrameOutcome::Inconclusive);
        assert_eq!(t.observe(&folded()), FrameOutcome::Inconclusive);
        // two in a row do
        assert_eq!(t.observe(&folded()), FrameOutcome::Reconciled);
    }

    #[test]
    fn a_cross_street_phantom_fold_recovery_is_withheld_not_rejoined() {
        // Finding 5 (review): a provisional fold on the flop that reads back in only AFTER the turn
        // card has appeared must NOT be reversed. Committing a cross-street reversal on an unconfirmed
        // in-read would fabricate a flop CHECK for the seat (and later re-stamp its fold on the wrong
        // street) — both chip-invisible, so the reconcile gate can't catch them. The seat stays OUT
        // (the street-close skips it, no fabricated check), the fold stands, and the frame is withheld.
        let turn_in = |in2| {
            board_frame(
                &["2c", "7d", "9h", "Jd"],
                vec![
                    seat("1", Some(200.0), Some(0.0), Some(true)),
                    seat("2", Some(95.0), Some(0.0), in2),
                    seat("3", Some(90.0), Some(0.0), Some(true)),
                ],
            )
        };
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // Flop: seat 2 phantom-folds. board_frame has pot: None ⇒ Inconclusive ⇒ the fold is
        // PROVISIONAL (never corroborated). Records Fold@street1.
        t.observe(&board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(false)),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
        ));
        // Turn: seat 2 reads back in AFTER the turn card. The in-read is on a different street than
        // its provisional Fold@flop ⇒ an unresolvable vision CONFLICT (we can't know which street it
        // folded on): the whole frame is withheld (rolled back to Inconclusive) and the hand is
        // tainted. No fabricated flop check, no dropped fold — the log is exactly the lone Fold@flop.
        assert_eq!(t.observe(&turn_in(Some(true))), FrameOutcome::Inconclusive);
        assert_eq!(
            t.actions(),
            &[a("2", 1, ActKind::Fold, None, None)],
            "a cross-street recovery must not fabricate a flop check or drop the fold: {:?}",
            t.actions()
        );
        // A 2nd cross-street in-read is still an unresolvable conflict ⇒ withheld, log unchanged.
        // The fold is never reversed across a street.
        assert_eq!(t.observe(&turn_in(Some(true))), FrameOutcome::Inconclusive);
        assert_eq!(t.actions(), &[a("2", 1, ActKind::Fold, None, None)]);
    }

    #[test]
    fn a_disputed_fold_that_goes_cross_street_taints_the_hand() {
        // Finding 1 (review #6): a PROVISIONAL fold contradicted by a confident in-read on a LATER
        // street is unresolvable — the seat may have folded on the fold's street (in-read was a
        // misread) or been live then and folded later (fold is on the wrong street, with a missing
        // action). We cannot tell, so the fold must NOT later be corroborated into an actionable log.
        // The hand is TAINTED: every subsequent frame is non-actionable until the next clean deal.
        let flop_pass = FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(false)),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
            board: vec!["2c".into(), "7d".into(), "9h".into()],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(15.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        let turn_frame = |in_hand2| FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), in_hand2),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
            board: vec!["2c".into(), "7d".into(), "9h".into(), "Jd".into()],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(15.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        // F1 flop (Pass): seat 2 folds. Fold@flop, out_streak=1 ⇒ provisional, Inconclusive.
        assert_eq!(t.observe(&flop_pass), FrameOutcome::Inconclusive);
        // F2 turn: seat 2 reads IN, one street past its fold ⇒ cross-street conflict ⇒ taints + withheld.
        assert_eq!(
            t.observe(&turn_frame(Some(true))),
            FrameOutcome::Inconclusive
        );
        // F3,F4 turn (Pass): seat 2 reads OUT again. Its out-reads would normally corroborate the fold
        // and make F4 Reconciled — but the hand is tainted, so it stays non-actionable.
        assert_eq!(
            t.observe(&turn_frame(Some(false))),
            FrameOutcome::Inconclusive
        );
        assert_eq!(
            t.observe(&turn_frame(Some(false))),
            FrameOutcome::Inconclusive,
            "a fold disputed across a street must never corroborate into an actionable frame"
        );
    }

    #[test]
    fn a_bet_is_not_attributed_to_a_seat_disputing_its_fold() {
        // Finding 2 (review #6): while a seat's fold is being disputed (tracked OUT, reading in but not
        // yet confirmed over FOLD_CONFIRM_FRAMES), the tracker must NOT attribute a bet to it — that
        // would leave a Fold followed by a bet by the same player, a self-contradictory log the chip
        // gate can mask. A bet is attributed only once the reversal commits and the seat is tracked in.
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        // F1 preflop (pot unread ⇒ Inconclusive): seat 2 folds. Fold@preflop, provisional.
        let fold = preflop_pot(
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(false)),
                seat("3", Some(90.0), Some(10.0), Some(true)),
            ],
            None,
        );
        assert_eq!(t.observe(&fold), FrameOutcome::Inconclusive);
        // F2 preflop: seat 2 reads back IN with a RAISED bet (stack 95→40, bet 60). The reversal is
        // unconfirmed (1 in-read), so the seat stays OUT and its bet must NOT be attributed. With no
        // bet attributed, the seat's dropped stack (40, tracked folded) contradicts the chip gate, so
        // the frame is withheld as Failed (rolled back). Were the bet wrongly attributed, it would mask
        // that contradiction and let the self-contradictory log (Fold then bet) reconcile.
        let dispute_bet = preflop_pot(
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(40.0), Some(60.0), Some(true)),
                seat("3", Some(90.0), Some(10.0), Some(true)),
            ],
            None,
        );
        assert_eq!(t.observe(&dispute_bet), FrameOutcome::Failed);
        assert_eq!(
            t.actions(),
            &[a("2", 0, ActKind::Fold, None, None)],
            "a bet must never be attributed to a seat still tracked folded: {:?}",
            t.actions()
        );
    }

    #[test]
    fn clean_start_pot_must_reconcile() {
        let mut t = HandTracker::default();
        // a frame whose pot (999) contradicts the posted blinds (5+10=15) is a misread / mid-hand
        // join masquerading as a deal — start no hand (forced-pot guard on the hole-change signal).
        let mut f = clean_preflop(&["Ah", "Kd"]);
        f.pot = Some(999.0);
        assert_eq!(t.observe(&f), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None);
        // a blind-consistent pot starts the hand.
        f.pot = Some(15.0);
        assert_eq!(t.observe(&f), FrameOutcome::NewHand);
        assert_eq!(t.hand_id(), Some("1".into()));
    }

    #[test]
    fn observe_reports_explicit_outcomes() {
        let mut t = HandTracker::default();
        assert_eq!(t.last_outcome(), FrameOutcome::NoHand); // nothing observed yet
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        // an in-play raise (seat 3 to 60: stack 90→40, pot 65) reconciles.
        let raise = FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(40.0), Some(60.0), Some(true)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(65.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(t.observe(&raise), FrameOutcome::Reconciled);
        assert_eq!(t.last_outcome(), FrameOutcome::Reconciled);
        // the same raise but with a contradicting pot → Failed (withheld, rolled back).
        let mut bad = raise.clone();
        bad.pot = Some(999.0);
        assert_eq!(t.observe(&bad), FrameOutcome::Failed);
        // an in-play frame with the pot and every stack unread → Inconclusive (design A4).
        let unread = FrameState {
            seats: vec![
                seat("1", None, None, Some(true)),
                seat("2", None, None, Some(true)),
                seat("3", None, None, Some(true)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: None,
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(t.observe(&unread), FrameOutcome::Inconclusive);
    }

    /// A clean deal whose pot was not read cannot be POSITIVELY reconciled, so it is `Inconclusive`
    /// (not `NewHand`) AND no baseline is frozen from the incomplete frame (no start_stacks). The
    /// hand is baselined only when a complete clean-start frame arrives (security review, R5 #2).
    #[test]
    fn clean_deal_with_unread_pot_is_inconclusive() {
        let mut t = HandTracker::default();
        let mut f = clean_preflop(&["Ah", "Kd"]);
        f.pot = None;
        assert_eq!(t.observe(&f), FrameOutcome::Inconclusive);
        assert_eq!(t.start_stack("1"), None); // NOT frozen from an incomplete deal
        assert_eq!(t.hand_id(), None);
        // once the pot reads, the deal baselines positively.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        assert_eq!(t.start_stack("1"), Some(200.0));
    }

    /// An in-play frame with a seat's stack unread cannot be positively verified → `Inconclusive`,
    /// never `Reconciled`. A partial frame is never actionable (security review, finding #2).
    #[test]
    fn partial_in_play_frame_is_inconclusive_not_pass() {
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        let full = FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(40.0), Some(60.0), Some(true)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(65.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(t.observe(&full), FrameOutcome::Reconciled);
        let mut partial = full.clone();
        partial.seats[1].stack = None; // one seat's stack did not read
        assert_eq!(t.observe(&partial), FrameOutcome::Inconclusive);
    }

    /// A NEW-deal signal (different hole, empty board) whose pot contradicts the posted blinds is a
    /// misread: the OLD hand is DROPPED (not kept) and no bogus hand starts (security review, #3).
    #[test]
    fn new_deal_with_contradictory_pot_drops_the_old_hand() {
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        assert_eq!(t.hand_id(), Some("1".into()));
        let mut bogus = clean_preflop(&["7c", "7d"]);
        bogus.pot = Some(999.0);
        assert_eq!(t.observe(&bogus), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None); // old hand dropped, no bogus hand started
    }

    /// A COMPLETE two-card hole that differs from the tracked hand, on a frame NOT accepted as a
    /// clean start (here a non-empty board), invalidates the tracked hand — never attribute against
    /// a hand with different hole cards (security review, finding #4).
    #[test]
    fn differing_complete_hole_without_clean_start_drops_hand() {
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        let mut f = board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
        );
        f.hole = vec!["7c".into(), "7d".into()]; // a different complete hole, no clean start
        assert_eq!(t.observe(&f), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None);
    }

    /// Table-driven PASS-PATH coverage (security review R5 self-review): a baselined hand observing
    /// one in-play raise. The control frame (everything read & consistent) is `Reconciled`; each
    /// single-input perturbation that LEAVES a needed read missing is `Inconclusive`; a contradiction
    /// is `Failed`. Proves "every input the Pass verdict rests on is read-and-consistent, else not a
    /// Pass" across the combinations, so acting only ever follows a positively reconciled frame.
    #[test]
    fn pass_requires_every_input_read_and_consistent() {
        // seat 3 opens to 60 (stack 90→40); blinds 5/10; pot 65. Everything read.
        let good = || FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(40.0), Some(60.0), Some(true)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(65.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        // (label, single-input perturbation of the control frame, expected verdict)
        type Case = (&'static str, fn(&mut FrameState), FrameOutcome);
        let cases: Vec<Case> = vec![
            ("all read & consistent", |_f| {}, FrameOutcome::Reconciled),
            ("pot unread", |f| f.pot = None, FrameOutcome::Inconclusive),
            (
                "a tracked seat's stack unread",
                |f| f.seats[1].stack = None,
                FrameOutcome::Inconclusive,
            ),
            (
                "an in-hand seat's bet unread",
                |f| f.seats[2].bet = None,
                FrameOutcome::Inconclusive,
            ),
            (
                "an in-hand seat's fold status unread",
                |f| f.seats[2].in_hand = None,
                FrameOutcome::Inconclusive,
            ),
            (
                "a garbled board (2 cards)",
                |f| f.board = vec!["2c".into(), "7d".into()],
                FrameOutcome::Inconclusive,
            ),
            (
                "the pot contradicts the stacks",
                |f| f.pot = Some(999.0),
                FrameOutcome::Failed,
            ),
        ];
        for (label, mutate, want) in cases {
            let mut t = HandTracker::default();
            assert_eq!(
                t.observe(&clean_preflop(&["Ah", "Kd"])),
                FrameOutcome::NewHand,
                "{label}: baseline deal"
            );
            let mut f = good();
            mutate(&mut f);
            assert_eq!(t.observe(&f), want, "case: {label}");
        }

        // Board street-regression (non-empty, so NOT a board-reset deal signal): advance preflop →
        // flop → turn, then a frame whose board shrank back to the flop is rejected by board_ok.
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        let postflop = |board: Vec<String>| FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
            board,
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(15.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(
            t.observe(&postflop(vec!["2c".into(), "7d".into(), "9h".into()])),
            FrameOutcome::Reconciled
        );
        assert_eq!(
            t.observe(&postflop(vec![
                "2c".into(),
                "7d".into(),
                "9h".into(),
                "Ts".into()
            ])),
            FrameOutcome::Reconciled
        );
        // board shrank from turn (street 2) back to flop (street 1) — a misread, never a positive read
        assert_eq!(
            t.observe(&postflop(vec!["2c".into(), "7d".into(), "9h".into()])),
            FrameOutcome::Inconclusive
        );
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
        // seat 3 is deep enough (start 300) to call a 3-bet; a blind-consistent pot (5+10) baselines.
        t.observe(&FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(290.0), Some(10.0), Some(true)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(15.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        });
        // seat 3 raises to 60 (stack 300→240).
        t.observe(&preflop_with(vec![
            seat("1", Some(200.0), Some(0.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(240.0), Some(60.0), Some(true)),
        ]));
        // seat 1 three-bets to 180 (stack 200→20).
        t.observe(&preflop_with(vec![
            seat("1", Some(20.0), Some(180.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(240.0), Some(60.0), Some(true)),
        ]));
        // seat 3 calls to 180 (stack 300→120).
        t.observe(&preflop_with(vec![
            seat("1", Some(20.0), Some(180.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(120.0), Some(180.0), Some(true)),
        ]));
        assert_eq!(
            t.actions(),
            &[
                a("3", 0, ActKind::Raise, Some(60.0), None),
                a("1", 0, ActKind::Raise, Some(180.0), None),
                a("3", 0, ActKind::Call, Some(180.0), None),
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
        // seat 2 is short (start 40): an all-in call for 40 is BELOW the 100 max and chip-consistent.
        t.observe(&FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(35.0), Some(5.0), Some(true)), // start 40
                seat("3", Some(90.0), Some(10.0), Some(true)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(15.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        });
        // seat 1 raises big to 100 (stack 200→100).
        t.observe(&preflop_with(vec![
            seat("1", Some(100.0), Some(100.0), Some(true)),
            seat("2", Some(35.0), Some(5.0), Some(true)),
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
                a("1", 0, ActKind::Raise, Some(100.0), None),
                a("2", 0, ActKind::Call, Some(40.0), None),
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
    fn street_tracks_board_count_and_actions_carry_the_street() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // This test exercises STREET tracking only, not chip reconciliation: seat 3's stack is left
        // unread (None) on the betting frames so the reconciliation gate is inconclusive for it and
        // the bets (independent reads) attribute freely. seats 1/2 stay chip-consistent.
        // flop (3 cards) → street 1: a bet carries street 1.
        t.observe(&board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", None, Some(50.0), Some(true)),
            ],
        ));
        // turn (4 cards) → street 2.
        t.observe(&board_frame(
            &["2c", "7d", "9h", "Jd"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", None, Some(80.0), Some(true)),
            ],
        ));
        // river (5 cards) → street 3.
        t.observe(&board_frame(
            &["2c", "7d", "9h", "Jd", "Qs"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", None, Some(120.0), Some(true)),
            ],
        ));
        assert_eq!(
            t.actions(),
            &[
                a("3", 1, ActKind::Bet, Some(50.0), None),
                a("3", 2, ActKind::Bet, Some(80.0), None),
                a("3", 3, ActKind::Bet, Some(120.0), None),
            ]
        );
    }

    #[test]
    fn flop_check_around_emits_checks_clockwise_preflop_does_not() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // to the flop, nobody bet (board 3, all bets 0): preflop is NOT a check-around.
        t.observe(&board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
        ));
        // the turn appears with the flop still un-bet → the flop checked around, clockwise from the
        // flop's first-to-act (SB = button+1 = seat "2"): checks for 2, 3, 1 at street 1.
        t.observe(&board_frame(
            &["2c", "7d", "9h", "Jd"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
        ));
        assert_eq!(
            t.actions(),
            &[
                a("2", 1, ActKind::Check, None, None),
                a("3", 1, ActKind::Check, None, None),
                a("1", 1, ActKind::Check, None, None),
            ]
        );
    }

    #[test]
    fn flop_bet_and_call_at_street_one() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        t.observe(&board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
        )); // flop, no action
        t.observe(&board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(45.0), Some(50.0), Some(true)),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
        )); // seat 2 bets 50
        t.observe(&board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(45.0), Some(50.0), Some(true)),
                seat("3", Some(40.0), Some(50.0), Some(true)),
            ],
        )); // seat 3 calls 50
        assert_eq!(
            t.actions(),
            &[
                a("2", 1, ActKind::Bet, Some(50.0), None),
                a("3", 1, ActKind::Call, Some(50.0), None),
            ]
        );
    }

    #[test]
    fn two_folds_in_one_frame_ordered_clockwise_from_first_to_act() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        t.observe(&board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", Some(90.0), Some(0.0), Some(true)),
            ],
        )); // flop
            // seats "3" and "1" both drop in one sparse-poll frame. Clockwise from the flop's
            // first-to-act (seat "2"), the order is 2,3,1 → fold("3") BEFORE fold("1") (NOT seat order).
        t.observe(&board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(false)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", Some(90.0), Some(0.0), Some(false)),
            ],
        ));
        assert_eq!(
            t.actions(),
            &[
                a("3", 1, ActKind::Fold, None, None),
                a("1", 1, ActKind::Fold, None, None),
            ]
        );
    }

    #[test]
    fn mid_hand_join_starts_no_hand_then_recovers_on_a_clean_deal() {
        let mut t = HandTracker::default();
        // joined mid-hand: the first frame already has a flop.
        let mut mid = clean_preflop(&["Ah", "Kd"]);
        mid.board = vec!["2c".into(), "7d".into(), "9h".into()];
        t.observe(&mid);
        assert_eq!(t.hand_id(), None);
        assert!(t.actions().is_empty());
        // the next deal arrives clean (empty board, hole read) → the tracker recovers.
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        assert_eq!(t.hand_id(), Some("1".into()));
    }

    #[test]
    fn over_bb_bet_on_the_first_frame_starts_no_hand() {
        let mut t = HandTracker::default();
        // board empty and hole read, but a seat has already put in MORE than the big blind →
        // voluntary action already happened → we joined mid-hand, not at a clean deal.
        let mut f = clean_preflop(&["Ah", "Kd"]);
        f.seats[0] = seat("1", Some(140.0), Some(60.0), Some(true)); // 60 > bb 10
        t.observe(&f);
        assert_eq!(t.hand_id(), None);
        assert!(t.actions().is_empty());
    }

    #[test]
    fn board_reset_with_a_big_pot_is_a_misread_not_a_deal() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"])); // hand 1
                                                  // a preflop open to 60 so there is a log (and a built-up pot) to preserve.
        t.observe(&preflop_with(vec![
            seat("1", Some(200.0), Some(0.0), Some(true)),
            seat("2", Some(95.0), Some(5.0), Some(true)),
            seat("3", Some(40.0), Some(60.0), Some(true)),
        ]));
        // to the flop: a new street, current bets back to 0, but the pot carries the preflop money.
        t.observe(&board_frame(
            &["2c", "7d", "9h"],
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", Some(40.0), Some(0.0), Some(true)),
            ],
        ));
        let before = t.actions().to_vec();
        assert_eq!(before.len(), 1); // the preflop open raise
                                     // a transient misread: the community cards flicker to empty, current bets read 0, hole
                                     // unchanged — but the pot is far beyond the blinds. The secondary/board-reset guard treats
                                     // this as a mid-hand board MISREAD, not a fresh deal: no new hand, and the log is preserved
                                     // (no seat bet exceeds the bb here, so only the pot guard can reject it).
        t.observe(&FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(0.0), Some(true)),
                seat("3", Some(40.0), Some(0.0), Some(true)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(135.0), // ≫ sb+bb+ante (+bb) = 30
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        });
        assert_eq!(t.hand_id(), Some("1".into())); // still hand 1 — not a new deal
        assert_eq!(t.actions(), before.as_slice()); // log preserved, no spurious action
    }

    #[test]
    fn incomplete_deal_baselines_nothing() {
        // security review R5 #2: a deal with ANY dealt-in seat not fully read cannot be baselined
        // (freezing a partial start-stack set would corrupt later reconciliation). The whole deal is
        // withheld as Inconclusive — NO seat is captured — until a complete clean-start frame arrives.
        let mut t = HandTracker::default();
        let mut f = clean_preflop(&["Ah", "Kd"]);
        f.seats[1] = seat("2", None, Some(5.0), Some(true)); // stack unread
        f.seats[2] = seat("3", Some(90.0), None, Some(true)); // bet unread
        assert_eq!(t.observe(&f), FrameOutcome::Inconclusive);
        assert_eq!(t.start_stack("1"), None); // not frozen — the deal is pending, not baselined
        assert_eq!(t.start_stack("2"), None);
        assert_eq!(t.start_stack("3"), None);
        assert_eq!(t.hand_id(), None);
        // once every dealt-in seat reads, the deal baselines all seats at once.
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        assert_eq!(t.start_stack("1"), Some(200.0));
        assert_eq!(t.start_stack("2"), Some(100.0));
        assert_eq!(t.start_stack("3"), Some(100.0));
    }

    /// security review R6 #1 (HIGH): a FOLDED seat's stack invariant must still run (on its stack
    /// alone — its committed total is final) even when its bet is unread; a skipped check must not
    /// let a contradiction slip through to `Pass`.
    #[test]
    fn folded_seat_contradiction_is_caught_with_unread_bet() {
        let mut t = HandTracker::default();
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::NewHand
        );
        // seat 2 folds (complete, chip-consistent). The fold is recorded but not yet confirmed (1 of
        // FOLD_CONFIRM_FRAMES out-reads) ⇒ the frame is withheld (Inconclusive); the contradiction
        // below is caught regardless of fold confirmation.
        assert_eq!(
            t.observe(&preflop_pot(
                vec![
                    seat("1", Some(200.0), Some(0.0), Some(true)),
                    seat("2", Some(95.0), Some(5.0), Some(false)),
                    seat("3", Some(90.0), Some(10.0), Some(true)),
                ],
                Some(15.0),
            )),
            FrameOutcome::Inconclusive
        );
        // the folded seat's stack now implies 50 chips left it (not the 5 it committed), with its
        // BET unread and the POT unread so only the stack invariant can catch it.
        assert_eq!(
            t.observe(&preflop_pot(
                vec![
                    seat("1", Some(200.0), Some(0.0), Some(true)),
                    seat("2", Some(50.0), None, Some(false)),
                    seat("3", Some(90.0), Some(10.0), Some(true)),
                ],
                None,
            )),
            FrameOutcome::Failed
        );
    }

    /// security review R6 #2: a limped/called pot (a third seat with chips in front) is NOT a fresh
    /// pre-action deal — clean-start rejects it rather than baselining a mid-action frame.
    #[test]
    fn a_limped_pot_is_not_a_clean_start() {
        let mut t = HandTracker::default();
        let f = FrameState {
            seats: vec![
                seat("1", Some(190.0), Some(10.0), Some(true)), // button limps the BB in
                seat("2", Some(95.0), Some(5.0), Some(true)),   // SB
                seat("3", Some(90.0), Some(10.0), Some(true)),  // BB
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(25.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(t.observe(&f), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None);
    }

    /// security review R6 #3: a clean start requires EVERY seat's dealt-in status to be read (not
    /// just that at least one of in_hand/stack is present) — else we might miscount who is in.
    #[test]
    fn clean_start_requires_every_seat_dealt_in_status() {
        let mut t = HandTracker::default();
        let mut f = clean_preflop(&["Ah", "Kd"]);
        f.seats[0].in_hand = None; // stack read, but dealt-in status unknown
        assert_eq!(t.observe(&f), FrameOutcome::Inconclusive);
        assert_eq!(t.hand_id(), None);
    }

    /// security review R6b #a (HIGH): a limp to the BB is NOT a clean start. Heads-up with both
    /// seats showing the BB (the SB seat did not post the SB) is rejected by the button-relative
    /// blind-position check (the old "every nonzero bet is some blind, count ≤ 2" accepted it).
    #[test]
    fn heads_up_double_bb_is_not_a_clean_start() {
        let mut t = HandTracker::default();
        let f = FrameState {
            seats: vec![
                seat("1", Some(190.0), Some(10.0), Some(true)), // button: should post SB 5, shows 10
                seat("2", Some(90.0), Some(10.0), Some(true)),  // BB 10
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(20.0),
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(t.observe(&f), FrameOutcome::NoHand);
        assert_eq!(t.hand_id(), None);
    }

    /// security review R6b #b: a chip tolerance that is not well below the blind scale cannot tell
    /// the blinds apart, so the clean-start check is withheld (Inconclusive), never trusted.
    #[test]
    fn coarse_tolerance_withholds_the_clean_start() {
        let mut t = HandTracker::with_chip_tol(6.0); // ≥ SB (5) and ≥ the blind gap (5)
        assert_eq!(
            t.observe(&clean_preflop(&["Ah", "Kd"])),
            FrameOutcome::Inconclusive
        );
        assert_eq!(t.hand_id(), None);
    }

    /// `with_chip_tol` clamps a non-finite/negative tolerance to the default (a NaN tolerance would
    /// make every `> tol` comparison false and defeat the gate).
    #[test]
    fn with_chip_tol_clamps_a_bad_tolerance() {
        assert_eq!(
            HandTracker::with_chip_tol(f64::NAN).chip_tol,
            DEFAULT_CHIP_TOL
        );
        assert_eq!(HandTracker::with_chip_tol(-5.0).chip_tol, DEFAULT_CHIP_TOL);
        assert_eq!(HandTracker::with_chip_tol(2.0).chip_tol, 2.0);
    }

    /// security review R6b #c: a seat shown out (`in_hand: false`) with chips still behind (a prior
    /// fold, not a bust) means action already happened — not a fresh pre-action deal.
    #[test]
    fn a_folded_but_chipped_seat_is_not_a_clean_start() {
        let mut t = HandTracker::default();
        let f = FrameState {
            seats: vec![
                seat("1", Some(200.0), Some(0.0), Some(false)), // folded pre-frame, still chipped
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(90.0), Some(10.0), Some(true)),
            ],
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot: Some(15.0),
            button: Some("2".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        };
        assert_eq!(t.observe(&f), FrameOutcome::Inconclusive);
        assert_eq!(t.hand_id(), None);
    }

    /// a preflop frame (hole unchanged) with the given seats and an explicit pot.
    fn preflop_pot(seats: Vec<SeatFrame>, pot: Option<f64>) -> FrameState {
        FrameState {
            seats,
            board: vec![],
            hole: vec!["Ah".into(), "Kd".into()],
            pot,
            button: Some("1".into()),
            sb: Some(5.0),
            bb: Some(10.0),
            ante: None,
        }
    }

    #[test]
    fn pot_invariant_advances_when_chips_reconcile() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"])); // start stacks 1→200, 2→100, 3→100
                                                  // seat 3 opens to 60: stack 90→40, pot 15→65 — the felt agrees with the log.
        t.observe(&preflop_pot(
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(40.0), Some(60.0), Some(true)),
            ],
            Some(65.0),
        ));
        assert_eq!(t.actions(), &[a("3", 0, ActKind::Raise, Some(60.0), None)]);
    }

    #[test]
    fn pot_mismatch_withholds_the_action() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // the same raise, but the pot reads far from what the log implies (65) → withhold.
        t.observe(&preflop_pot(
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(40.0), Some(60.0), Some(true)),
            ],
            Some(300.0),
        ));
        assert!(t.actions().is_empty()); // suspect action not appended
        assert_eq!(t.hand_id(), Some("1".into())); // hand unchanged this frame
    }

    #[test]
    fn stack_mismatch_withholds_the_action() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // seat 3's bet reads 60 but its stack did not drop (a stack misread): start 100 − 60 ≠ 90.
        t.observe(&preflop_pot(
            vec![
                seat("1", Some(200.0), Some(0.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(90.0), Some(60.0), Some(true)),
            ],
            Some(65.0),
        ));
        assert!(t.actions().is_empty());
    }

    #[test]
    fn both_pot_and_stacks_unread_passes_through() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // the raise is read, but neither pot nor stacks are — the gate is inconclusive and falls
        // back to the delta attribution (A4: never reject for missing data).
        t.observe(&preflop_pot(
            vec![
                seat("1", None, Some(0.0), Some(true)),
                seat("2", None, Some(5.0), Some(true)),
                seat("3", None, Some(60.0), Some(true)),
            ],
            None,
        ));
        assert_eq!(t.actions(), &[a("3", 0, ActKind::Raise, Some(60.0), None)]);
    }

    #[test]
    fn dropped_frame_undercount_is_withheld() {
        let mut t = HandTracker::default();
        t.observe(&clean_preflop(&["Ah", "Kd"]));
        // seat 1's stack dropped by 180 (it committed 180) but the bet read only 60 — an action the
        // sparse poll under-counted. The chip total does not reconcile → withheld; the hand never
        // completes from a story that contradicts the felt (safe).
        t.observe(&preflop_pot(
            vec![
                seat("1", Some(20.0), Some(60.0), Some(true)),
                seat("2", Some(95.0), Some(5.0), Some(true)),
                seat("3", Some(90.0), Some(10.0), Some(true)),
            ],
            Some(195.0),
        ));
        assert!(t.actions().is_empty());
        assert_eq!(t.hand_id(), Some("1".into()));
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
