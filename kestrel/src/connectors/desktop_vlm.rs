//! Loopback HTTP client for the VLM reader sidecar (feature `vlm-reader`).
//!
//! `reader.source: vlm` captures the whole frame and reads it through a resident Qwen3-VL sidecar
//! (started by `scripts/vlm-setup.sh`) instead of the region/template `StateReader`. This module is
//! the client: it POSTs the captured frame's path to the sidecar's `/read` and returns the M1 state
//! doc the sidecar emits — the same shape [`super::hand_tracker::FrameState::parse`] consumes.
//!
//! Fail-closed is the whole point: a sidecar that is down, slow, or answers with anything but a
//! 2xx + a well-formed `{doc}` body is an `Err`. The caller (`DesktopTransport::read_state`)
//! propagates that `Err`, so the `state` op fails rather than falling back to a template read — a
//! money read never comes from a guessed or stale source.

use serde_json::{json, Value};
use std::time::Duration;

/// POST `{frame, calibration}` to `<endpoint>/read` and return the sidecar's `doc` object.
///
/// - `endpoint` is a loopback base URL (e.g. `http://127.0.0.1:8807`); the sidecar reads the frame
///   from `frame`, a path on the same machine (the design's same-machine contract).
/// - `token`, when set, is sent as `X-VLM-Token` (the sidecar's optional shared secret).
/// - The whole call is bounded by `timeout`.
///
/// Any transport failure, a non-2xx status (ureq's default `http_status_as_error`), an unreadable
/// body, non-JSON, or a response missing `doc` is an `Err`.
pub fn read_doc(
    endpoint: &str,
    frame: &str,
    calibration: &str,
    timeout: Duration,
    token: Option<&str>,
) -> Result<Value, String> {
    let url = format!("{}/read", endpoint.trim_end_matches('/'));
    let body = json!({ "frame": frame, "calibration": calibration }).to_string();

    // A fresh agent per call: these reads are seconds apart (one per hand decision), so pooling buys
    // nothing, and a per-call agent keeps the bounded `timeout` local to this request. `proxy(None)`
    // + `max_redirects(0)`: the frame and token go straight to the loopback sidecar, never through
    // an environment/system proxy, and a 3xx can't bounce them to another host (cf. model_fetch).
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .proxy(None)
        .max_redirects(0)
        .build()
        .new_agent();

    let mut req = agent.post(&url).header("Content-Type", "application/json");
    if let Some(t) = token {
        req = req.header("X-VLM-Token", t);
    }
    // `http_status_as_error` is left at ureq's default (true), so a 4xx/5xx from the sidecar comes
    // back here as `Err` — fail-closed, never a silent template read.
    let mut resp = req
        .send(body.as_str())
        .map_err(|e| format!("vlm sidecar request failed: {e}"))?;
    // With redirects disabled a 3xx is returned as a normal response: require exactly 200 so a
    // sidecar that answers with anything but a read is an error, not a parsed body.
    if resp.status() != 200 {
        return Err(format!(
            "vlm sidecar returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let text = resp
        .body_mut()
        .with_config()
        .limit(8 << 20)
        .read_to_string()
        .map_err(|e| format!("vlm sidecar body read failed: {e}"))?;
    let parsed: Value =
        serde_json::from_str(&text).map_err(|e| format!("vlm sidecar sent non-JSON: {e}"))?;
    parsed
        .get("doc")
        .cloned()
        .ok_or_else(|| "vlm sidecar response missing 'doc'".to_string())
}

/// POST `{frame, target}` to `<endpoint>/ground` and return the PIXEL point to click for `target`.
///
/// - `Ok(Some([x, y]))` — the sidecar located the target. Coordinates are ALREADY pixels: the
///   sidecar owns the 0-1000→px rescale (its `ground.md` prompt pack), so the Rust side never
///   rescales. The px is validated finite and non-negative (a NaN/negative coordinate would be a
///   wild click — money-safety).
/// - `Ok(None)` — the sidecar reports the target is not visible (`point: null`). The caller decides
///   whether to fall back to a geometry target or abstain.
/// - `Err` — any transport failure, a non-200 status, an unreadable/non-JSON body, or a `point`
///   that is neither `null` nor a valid `[x, y]` (fail-closed).
pub fn ground_point(
    endpoint: &str,
    frame: &str,
    target: &str,
    timeout: Duration,
    token: Option<&str>,
) -> Result<Option<[f64; 2]>, String> {
    let url = format!("{}/ground", endpoint.trim_end_matches('/'));
    let body = json!({ "frame": frame, "target": target }).to_string();

    // Same loopback posture as `read_doc`: per-call agent, no env proxy, no redirect bounce.
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .proxy(None)
        .max_redirects(0)
        .build()
        .new_agent();

    let mut req = agent.post(&url).header("Content-Type", "application/json");
    if let Some(t) = token {
        req = req.header("X-VLM-Token", t);
    }
    let mut resp = req
        .send(body.as_str())
        .map_err(|e| format!("vlm sidecar request failed: {e}"))?;
    if resp.status() != 200 {
        return Err(format!(
            "vlm sidecar returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let text = resp
        .body_mut()
        .with_config()
        .limit(1 << 20)
        .read_to_string()
        .map_err(|e| format!("vlm sidecar body read failed: {e}"))?;
    let parsed: Value =
        serde_json::from_str(&text).map_err(|e| format!("vlm sidecar sent non-JSON: {e}"))?;
    let point = parsed
        .get("point")
        .ok_or_else(|| "vlm sidecar response missing 'point'".to_string())?;
    if point.is_null() {
        return Ok(None);
    }
    let arr = point
        .as_array()
        .filter(|a| a.len() == 2)
        .ok_or_else(|| "vlm sidecar 'point' is neither null nor [x, y]".to_string())?;
    let x = arr[0]
        .as_f64()
        .ok_or_else(|| "vlm sidecar 'point' x is not a number".to_string())?;
    let y = arr[1]
        .as_f64()
        .ok_or_else(|| "vlm sidecar 'point' y is not a number".to_string())?;
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
        return Err(format!(
            "vlm sidecar 'point' [{x}, {y}] is not a valid pixel"
        ));
    }
    Ok(Some([x, y]))
}
