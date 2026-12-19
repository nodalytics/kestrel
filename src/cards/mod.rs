//! Cards: the seven-card evaluator and suit-isomorphic hand indexing. The C++ Kestrel uses two C libraries for these
//! (PokerHandEvaluator and hand-isomorphism); these are Kestrel's own, numbered as those number, so the data pack's
//! bucket files and every recorded rank read the same. `cards_check` compares them with the C libraries.

pub mod eval;
pub mod index;
