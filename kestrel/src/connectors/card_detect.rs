//! Neural card detector for the desktop connector.
//!
//! All code that uses `ort` goes under `#[cfg(feature = "neural-reader")]`, so the default build
//! compiles without it.

// links the optional crate until the detector uses it (cargo warns about an unused dependency)
#[cfg(feature = "neural-reader")]
use ort as _;
