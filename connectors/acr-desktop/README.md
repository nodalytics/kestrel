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

- Ranks **10/13**: `2 3 4 8 9 10 J Q K A`
- Suits **4/4**: `clubs diamonds hearts spades` (re-harvested clean, fixing the
  bad `suits_vm` diamonds/spades)
- Cross-frame leave-one-frame-out: rank 11/13, suit 12/18, **0 wrong reads**
  (every miss is a safe reject, not a misread)

**Missing: ranks `5 6 7`** — they appear on no available VM frame yet.
Digit (0–9) templates for the number reader are **not here yet** and also need
a frame with a `7` in a stack.

## Regenerating / adding cards

```
cargo run -p kestrel-poker --example harvest_cards -- <poker-apis-dir> connectors/acr-desktop/templates
```

Frames are read from `<poker-apis-dir>/.secrets/vm_captures` (not committed).
To add the missing ranks: capture VM frames showing `5`/`6`/`7` on the board,
add rows to the `ENTRIES` table in `kestrel/examples/harvest_cards.rs`, and
re-run. The tool prints a cross-frame check so regressions are visible.
