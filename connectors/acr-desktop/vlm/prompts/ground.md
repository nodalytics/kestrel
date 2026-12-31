# Ground prompt pack

`point_template` is consumed by the sidecar's `/ground` endpoint: `{w}`/`{h}` are the frame size
and `{q}` is the target phrase the connector asks to locate. Braces in the JSON example are doubled
so Python `str.format` leaves them literal. The model returns 0-1000 normalized coordinates; the
sidecar rescales them to pixels before returning (single source of truth — the Rust side does NOT
rescale again). `targets` documents the standard phrases the control path sends; it is reference
only, not parsed.

## point_template
This is a screenshot {w} pixels wide and {h} pixels tall. Locate: {q}. Respond with ONLY a JSON object {{"x": <int>, "y": <int>}} giving the pixel coordinates (from the top-left) of the point to click, or {{"x": null, "y": null}} if it is not visible.

## targets
- Fold: "the Fold button"
- Call/Check: "the Call or Check button"
- Raise/Bet: "the Raise or Bet button"
- Bet-size presets: "the Min button", "the 1/2 pot button", "the 3/4 pot button", "the Pot button", "the All-In button"
