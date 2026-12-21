//! Game-selection decision core — connection-agnostic.
//!
//! The logic for *which* game to enter by bankroll and edge: candidate model,
//! per-format EV (`edge`), common-currency scorer (`score`), bankroll
//! policy/gate (`bankroll`), and the edge prior (`prior`). Pure decision logic
//! with no connector/transport dependency, so any connection — the desktop
//! connector today, an API/ACPC connector later — reuses it. The desktop
//! runtime that drives it lives in `crate::connectors::grind`. Design:
//! poker-apis/docs/kestrel-rust/2026-12-20-game-selection-autopilot-design.md

pub mod bankroll;
pub mod candidate;
pub mod edge;
pub mod prior;
pub mod score;
