//! Game-selection auto-pilot — Phase 1a (spins selection dry-run).
//!
//! Decides *which* game to enter, by bankroll and edge: scan the lobby,
//! score candidates to a common currency, gate by bankroll policy, pick the
//! best, and (in dry-run) log the buy-in it would make — committing nothing.
//! Design: poker-apis/docs/kestrel-rust/2026-12-20-game-selection-autopilot-design.md

pub mod bankroll;
pub mod candidate;
pub mod edge;
pub mod score;
