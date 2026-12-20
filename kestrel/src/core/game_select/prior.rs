//! The game-selection edge prior (Bayesian shrink-to-prior) — the reusable
//! math. The realized results come from a connection-specific log (e.g.
//! `connectors::grind::ledger`); this module only turns them into an edge.

/// Prior strength (pseudo-count) for the shrink-to-prior edge estimate.
pub const PRIOR_N: f64 = 20.0;

/// Shrink-to-prior posterior mean of the edge: pulls from `prior` toward the
/// mean of `results` as evidence accumulates.
pub fn posterior_edge(prior: f64, prior_n: f64, results: &[f64]) -> f64 {
    let n = results.len() as f64;
    let sum: f64 = results.iter().sum();
    (prior * prior_n + sum) / (prior_n + n)
}

/// The learned edge prior from realized results (0.0 when there are none),
/// using a 0-centred prior of strength `PRIOR_N`.
pub fn prior_edge(results: &[f64]) -> f64 {
    posterior_edge(0.0, PRIOR_N, results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posterior_shrinks_to_prior_then_to_data() {
        assert!((posterior_edge(0.0, 10.0, &[]) - 0.0).abs() < 1e-9); // no data → prior
        let p = posterior_edge(0.0, 1.0, &[0.2, 0.2, 0.2, 0.2]); // data pulls up
        assert!(p > 0.0 && p < 0.2);
    }

    #[test]
    fn prior_edge_is_zero_without_results() {
        assert_eq!(prior_edge(&[]), 0.0);
    }
}
