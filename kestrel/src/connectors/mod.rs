//! The connectors, ported from the C++ `connectors/` (research/kestrel-cpp/PORTING.md lists what is ported).

pub mod advisory;
pub mod behaviour;
pub mod card_assign;
pub mod card_detect;
pub mod card_vision;
pub mod codec_acpc;
pub mod connector;
pub mod desktop;
#[cfg(feature = "vlm-reader")]
pub mod desktop_vlm;
pub mod digit_vision;
pub mod gateway;
pub mod gossip;
pub mod grind;
pub mod hand_tracker;
pub mod http;
pub mod model_fetch;
#[cfg(any(feature = "neural-reader", feature = "vlm-reader", test))]
pub(crate) mod number_read;
pub use crate::core::json_util;
pub mod observe_score;
pub mod opponents;
pub mod profile;
pub mod read_eval;
pub mod server;
pub mod session;
pub mod store;
pub mod ui_vision;
#[cfg(feature = "vnc")]
pub mod vnc;
pub mod yaml;
