# spin3max read-gate fixtures

Hand-verified labels for the offline reading gate (`kestrel/examples/read_eval.rs`) that calibrates
`connectors/acr-desktop/spin3max.yaml`. Each `<name>.label.json` is the ground truth for a capture
`<name>.png`.

**The capture PNGs are NOT in the repo.** They show a live table (other players' data), so they live
only under `.secrets/vm_captures/` in the working tree and are never committed. Only the labels here —
card codes, stacks, seat ids and the UI booleans, with no account or table identifier — are checked in.

## Running the gate

Put the five captures next to these labels (same basenames) in a scratch dir, then:

```
cp .secrets/vm_captures/spin3max_*.png /tmp/spin3max-eval/
cp connectors/acr-desktop/fixtures/spin3max/*.label.json /tmp/spin3max-eval/
cargo run -p kestrel-poker --example read_eval -- \
    connectors/acr-desktop/spin3max.yaml /tmp/spin3max-eval
# expect: GATE PASSED (zero wrong)
```

## What each frame exercises

- `spin3max_myturn_6dJd_3handed` — preflop, hero to act, 3-handed: stacks, button (seat 3), `to_act`.
- `spin3max_showdown_6hTc6cKcAc_headsup` — heads-up showdown: `finished`, button (seat 2), busted hero.
- `spin3max_rabbitboard_3handed_seats` — **negative test**: the folded "rabbit" board must read `[]`
  (the card reader rejects the rabbit icons), not a card.
- `spin3max_showdown_3s4c6h6dJs`, `spin3max_showdown_As8c6d5dTs` — full community boards.

## Zero-wrong contract

A non-null read that differs from the label is WRONG and fails the gate. A `null`/short read against a
labelled value is a safe REJECT (reported, does not fail). Several slots reject by design on this capture
set — see the calibration notes in `spin3max.yaml` (italic bet/pot digits, hero cards cropped by the
name banner, heads-up blue-table board suits). Rejecting beats misreading a money field.
