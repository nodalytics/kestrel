# ACR desktop connector — card templates

Rust-normalized, VM-skin card glyph templates for the desktop connector's
`card_vision` recognizer (`transport.cards.ranks_dir` / `suits_dir`).

- `templates/ranks/` — 64×64 rank glyphs (`<rank>_<frame>_<slot>.png`)
- `templates/suits/` — 64×64 suit symbols (`<suit>_<frame>_<slot>.png`)

These are abstract glyph shapes (no account/player data). They are produced
by, and must stay matched to, the recognizer's own normalization — do not
hand-edit them, regenerate instead.

## Why not glance's templates

Templates are skin- and profile-specific. glance's complete set
(`ranks_6max`/`suits_6max`) is colour-gated under its "simulator" profile and
misreads under a grayscale pure-template reader (observed: 3♥→8, 8♠→diamonds).
`ranks_vm` is incomplete and `suits_vm`'s diamonds/spades are mis-harvested.
So the connector harvests its own set with the Rust pipeline.

## Coverage

- Ranks **13/13** (complete): `2 3 4 5 6 7 8 9 10 J Q K A`
- Suits **4/4**: `clubs diamonds hearts spades` (re-harvested clean, fixing the
  bad `suits_vm` diamonds/spades)
- Cross-frame leave-one-frame-out: rank 13/15, suit 12/18, **0 wrong reads**
  (every miss is a safe reject, not a misread)
- Digits **10/10** (`0`–`9`) + `$`, harvested from three 9-max stack frames

`5 6 7` were harvested from a maximized 9-max observe table (bigger cards; same
client skin, so the normalized glyphs match the 6-max set). Only `5 6 7` were
taken from those frames — adding big-card copies of ranks that already had
6-max templates caused `8`<->`9` cross-size confusion.

## Digits (`digits/`)

Number-reader templates for ACR stack/bet/pot amounts (`digit_vision::DigitReader`),
harvested with `digit_vision::harvest_number` so they match what the reader
produces at read time. Complete `0`–`9` plus the leading `$` (dropped at read
time), taken from three 9-max "Calhan" stack frames.

- Leave-one-frame-out cross-frame read: 21/26 OK, 5 safe rejects, **0 wrong**.
  The rejects are the genuinely hard cases (a dimmed sit-out stack, a folded
  seat, an `8`/`0`-confusable `80`) — a reject returns `value: null`, never a
  wrong number. Money-safety rests on a complete set + a reject margin + a
  decimal rule (0 or 2 places; a 4+ digit integer with no point is a missed
  decimal and is rejected) + verify-after-act; see the `digit_vision` module
  doc. More sample frames would lower the reject rate.

## Regenerating / adding cards

```
cargo run -p kestrel-poker --example harvest_cards -- <poker-apis-dir> connectors/acr-desktop/templates
```

Frames are read from `<poker-apis-dir>/.secrets/vm_captures` (not committed).
To add cards: capture a VM frame showing them, add rows to the `ENTRIES` table
in `kestrel/examples/harvest_cards.rs` (give each the card's rect; a `""` suit
makes the entry rank-only), and re-run. The tool prints a cross-frame check so
regressions are visible.

Digits are regenerated the same way with the sibling tool (labelled stack
regions live in its `ENTRIES` table; it prints a leave-one-frame-out check):

```
cargo run -p kestrel-poker --example harvest_digits -- <poker-apis-dir> connectors/acr-desktop/templates
```

## Observe mode (paper trading)

Run a session where Kestrel **advises** moves but the connector **never touches
the desktop** — no money at risk, and a scoreable log of what Kestrel would do:

```
kestreld play <structured-connector> --model <9-max model> --out DIR --observe on
```

In observe mode the desktop transport performs no mutating op (`click`, `type`,
and future navigation); each returns `{simulated:true, would:…}`. Every advised
decision is appended to `DIR/observe.jsonl` (action, options, hole, spot); the
outcome is the subsequent decisions plus the hand's record in `hands.jsonl`,
joined on `hand`. Observe mode needs a live table (structured codec) where
someone else advances the hand; it is rejected on acpc (heads-up bot protocol).
