//! Lobby game candidates and their format.

use serde_json::Value;

/// The game formats the selector can rank.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Spin,
    Cash,
    Mtt,
    Sng,
}

impl Format {
    /// stable lowercase tag used as the ledger's `format` column.
    pub fn tag(&self) -> &'static str {
        match self {
            Format::Spin => "spin",
            Format::Cash => "cash",
            Format::Mtt => "mtt",
            Format::Sng => "sng",
        }
    }
}

/// One game read from a lobby row: its format plus the economics the edge
/// model and bankroll policy need. `buyin` is in account currency; `field`
/// is the number of entrants/seats; `extra` carries format-specific detail.
#[derive(Clone, Debug)]
pub struct GameCandidate {
    pub format: Format,
    pub name: String,
    pub buyin: f64,
    pub field: u32,
    pub speed: Option<String>,
    pub extra: Value,
}
