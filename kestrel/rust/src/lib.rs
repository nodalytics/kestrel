//! Kestrel in Rust: the port of the C++ Kestrel (research/kestrel-cpp/PORTING.md lists every part and its status). Laid out as the C++
//! is: `core` (the game, the networks, ICM, the play rules) and `connectors` (the server, sessions and
//! platforms).

pub mod cards;
pub mod connectors;
pub mod core;
