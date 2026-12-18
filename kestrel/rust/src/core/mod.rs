//! The core, ported from the C++ `core/`. The arithmetic follows the C++ step for step, in f32 where it uses float and
//! f64 where it uses double, in the same order, so that on the same platform the two give the same bits;
//! `tools/compare_core_dumps.py` checks that, and `core_check` checks both against research's vectors.
//!
//! Every file of the C++ core is ported (PORTING.md), except the network's sets and attn architectures and its size
//! head, which no shipped model uses and which are refused.

pub mod buckets;
pub mod headsup;
pub mod icm;
pub mod json_util;
pub mod luck;
pub mod models;
pub mod net;
pub mod ninemax_search;
pub mod ninemax_spot;
pub mod play_rules;
pub mod practice;
pub mod random;
pub mod resolve;
pub mod table;
pub mod texassolver;

/// The C library's log-gamma, the one the C++ `std::lgamma` calls (Rust's std has none).
pub(crate) fn lgamma(x: f64) -> f64 {
    extern "C" {
        fn lgamma(x: f64) -> f64;
    }
    // SAFETY: lgamma reads only its argument (it also sets the C library's signgam, which nothing here reads)
    unsafe { lgamma(x) }
}

/// The C library's complementary error function, the one the C++ `std::erfc(double)` calls (Rust's std has none).
pub(crate) fn erfc(x: f64) -> f64 {
    extern "C" {
        fn erfc(x: f64) -> f64;
    }
    // SAFETY: erfc is a pure function of its argument
    unsafe { erfc(x) }
}

/// The C library's single-precision error function, the one the C++ `std::erf(float)` calls (Rust's std has none).
pub(crate) fn erff(x: f32) -> f32 {
    extern "C" {
        fn erff(x: f32) -> f32;
    }
    // SAFETY: erff is a pure function of its argument in every C library Kestrel builds against
    unsafe { erff(x) }
}
