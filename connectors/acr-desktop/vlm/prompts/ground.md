# Ground prompt pack

`point_template` is consumed by the sidecar's `/ground` endpoint: `{q}` is the target phrase the
connector asks to locate (the template no longer references the frame size — it asks for a
resolution-independent 0-1000 grid). Braces in the JSON example are doubled so Python `str.format`
leaves them literal. The model returns 0-1000 normalized coordinates; the sidecar
(`vlm_core.rescale_point`) converts them to pixels, clamped to the frame, before returning — the
single source of truth, the Rust side does NOT rescale again. The prompt and the code agree on the
0-1000 grid: a reply clearly outside that grid is rejected (no click) rather than rescaled. `targets`
documents the standard phrases the control path sends; it is reference only, not parsed.

## point_template
This is a screenshot. Locate: {q}. Respond with ONLY a JSON object {{"x": <int>, "y": <int>}} giving the location of the point to click on a 0-1000 grid: x runs from 0 at the left edge to 1000 at the right edge, y from 0 at the top to 1000 at the bottom. Respond with {{"x": null, "y": null}} if it is not visible.

## targets
- Fold: "the Fold button"
- Call/Check: "the Call or Check button"
- Raise/Bet: "the Raise or Bet button"
- Bet-size presets: "the Min button", "the 1/2 pot button", "the 3/4 pot button", "the Pot button", "the All-In button"
