//! Kestrel's core in Rust, ported from `kestrel/core` (C++). The arithmetic follows the C++ step for step, in f32
//! where it uses float and f64 where it uses double, in the same order, so that on the same platform the two give the
//! same bits; `tools/compare_core_dumps.py` checks that, and `core_check` checks both against research's vectors.
//!
//! Ported so far: the table (`table.cpp`), ICM (`icm.cpp`, without the sampled field ICM), the network's inputs and
//! its MLP forward pass (`net.cpp`; the sets and attn architectures and the size head are refused), and the play
//! rules (`play_rules.cpp`).

pub mod icm;
pub mod net;
pub mod play_rules;
pub mod table;

/// The C library's single-precision error function, the one the C++ `std::erf(float)` calls (Rust's std has none).
pub(crate) fn erff(x: f32) -> f32 {
    extern "C" {
        fn erff(x: f32) -> f32;
    }
    // SAFETY: erff is a pure function of its argument in every C library Kestrel builds against
    unsafe { erff(x) }
}
