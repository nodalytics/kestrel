//! The desktop auto-pilot runtime that drives the game-selection decision core
//! (`crate::core::game_select`): the balance adapter, the Store-backed results
//! ledger, and (later tasks) the lobby scan, the bounded director loop, and the
//! `grind` CLI. Phase 1a: the selection dry-run. Design:
//! poker-apis/docs/kestrel-rust/2026-12-20-game-selection-autopilot-design.md

pub mod balance;
pub mod cli;
pub mod director;
pub mod ledger;
pub mod play;
pub mod policy;
pub mod scan;
