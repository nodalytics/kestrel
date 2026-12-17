//! Search at decision time (`ninemax_search.cpp`). Ported so far: how an opponent is modelled, which a 9-max spot
//! carries; the search itself follows.

/// how one opponent plays, as a tilt of the network's own policy: its fold, call and raise probabilities multiplied
/// by these (then renormalised); 1, 1, 1 is the network itself
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpponentTilt {
    pub fold: f64,
    pub call: f64,
    pub raise: f64,
}

impl Default for OpponentTilt {
    fn default() -> Self {
        OpponentTilt {
            fold: 1.0,
            call: 1.0,
            raise: 1.0,
        }
    }
}
