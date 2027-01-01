# ACR desktop connector — card templates

Rust-normalized, VM-skin card glyph templates for the desktop connector's
`card_vision` recognizer (`transport.cards.ranks_dir` / `suits_dir`).

- `templates/ranks/` — 64×64 rank glyphs (`<rank>_<frame>_<slot>.png`)
- `templates/suits/` — 64×64 suit symbols (`<suit>_<frame>_<slot>.png`)

These are abstract glyph shapes (no account/player data). They are produced
by, and must stay matched to, the recognizer's own normalization — do not
hand-edit them, regenerate instead.

## Reading with a VLM (`reader.source: vlm`)

The templates above feed the default reader (regions + `card_vision` +
`digit_vision`). A connector can instead read the **whole frame** through a
local Qwen3-VL sidecar — no per-slot templates, no rect calibration — by
setting the reader source in `transport`:

```yaml
transport:
  type: vnc            # or the in-guest backend
  reader:
    source: vlm
    endpoint: http://127.0.0.1:8807   # the sidecar (loopback); default shown
    calibration: catlin6max           # connectors/acr-desktop/vlm/calibration/<name>.json
    timeout_ms: 8000                  # per-read bound; default shown
    # token: <shared secret>          # optional; falls back to $VLM_SIDECAR_TOKEN
```

The `state` op then captures one frame, POSTs it to the sidecar's `/read`, and
feeds the returned doc to the same `FrameState` the template reader produces —
so the tracker, model, and `act` path downstream are unchanged.

This needs a `vlm-reader` build (`cargo build -p kestrel-poker --features
vlm-reader`): a `source: vlm` spec on a build **without** the feature refuses to
load and names the feature, never silently falling back to the template reader.
Fail-closed holds at runtime too — a sidecar that is down, slow, or answers with
anything but a well-formed doc makes the `state` op error rather than return a
guessed or stale read.

Start and calibrate the sidecar with `scripts/vlm-setup.sh`; its contract,
prompts, and calibration format live in `vlm/README.md`.

## Acting with a VLM (`control.source: vlm`)

The control path has the same VLM option. Instead of clicking fixed
`control.targets` rects, the `act` op locates the named button on the live
frame with the sidecar's `/ground` and clicks there:

```yaml
transport:
  control:
    source: vlm
    endpoint: http://127.0.0.1:8807   # loopback only (enforced); default shown
    timeout_ms: 8000
    # token: ...                      # optional; else $VLM_SIDECAR_TOKEN
    targets:                          # OPTIONAL geometry FALLBACK, per target
      fold: [718, 699, 187, 45]
```

Fold grounds *the Fold button*, check/call *the Call or Check button*, and a
raise maps its requested size to the nearest bet-size preset (Min / ½ / ¾ / Pot
/ All-In) and grounds that button — no bet-field typing. The target phrases are
the ones in `vlm/prompts/ground.md`.

Money-safety is fail-closed: if the grounder cannot locate a target it falls
back to that target's geometry rect **only when one is configured**, otherwise
the op abstains (no click). After the click the table is re-read and the move is
confirmed to have registered (the action bar cleared, or chips/board/hole
changed consistently); an unconfirmed act halts rather than assuming success.
Like the reader, `control.source: vlm` needs a `vlm-reader` build and a loopback
endpoint — both are refused at load otherwise.

## Why not glance's templates

Templates are skin- and profile-specific. glance's complete set
(`ranks_6max`/`suits_6max`) is colour-gated under its "simulator" profile and
misreads under a grayscale pure-template reader (observed: 3♥→8, 8♠→diamonds).
`ranks_vm` is incomplete and `suits_vm`'s diamonds/spades are mis-harvested.
So the connector harvests its own set with the Rust pipeline.

## Suit profile (`cards.profile`)

The ACR spin/VM skin needs glance's **`simulator`** suit geometry: the pip is
cropped straight off the card (corner + centre fractions), not by walking the
corner glyph. The generic corner walk clips the pip on the tight spin card
rects and misreads the suit (3♥ read as 3♣). `spin3max.yaml` sets
`cards.profile: simulator`; the templates below are cut with the same crops, so
reads and templates stay aligned. glance also colour-gates red/black, which this
grayscale port cannot — so suit safety rests on clean pips + the reject margin.

## Coverage

- Ranks **13/13** (complete): `2 3 4 5 6 7 8 9 10 J Q K A` (the size-robust rank
  normalization reads spin cards from the 6/9-max set; spin frames alone cover
  only 7 ranks, so the rank set is unchanged)
- Suits **2/4** cut from the spin skin: `hearts clubs` (board pips, simulator
  profile). **`diamonds` and `spades` are PENDING a live BOARD capture** — in the
  frames on hand they appear only on hero hole cards, whose pip merges with the
  card's centre graphic in grayscale, so no clean pip can be cut. The board (3h
  Kc Qc) reads zero-wrong; a live table dealing a diamond/spade to the board is
  what the set still needs (see "Regenerating" below).
- `read_eval` gate on the maximized spin frames: **0 wrong** (board reads 3h Kc
  Qc; hero suits and the degraded overlay frame safely reject, never misread)
- Digits **10/10** (`0`–`9`) + `$`, harvested from three 9-max stack frames

`5 6 7` were harvested from a maximized 9-max observe table (bigger cards; same
client skin, so the normalized glyphs match the 6-max set). Only `5 6 7` were
taken from those frames — adding big-card copies of ranks that already had
6-max templates caused `8`<->`9` cross-size confusion.

`*_frames_*` and `*_spincap2_*` are `J Q 10` (board and hero) and `A 7` (hero) harvested
from the maximized 1280x800 spin skin, at the spec's own slot rects, because the 6-max
templates did not confirm those ranks there. They are not produced by `harvest_cards`:
the source frames are private. A hero crop must be cut from the widest rank region
(`0.65 x 0.65`); the region `harvest_rank` prefers truncates the glyph on the 70 px hero
cards, and such a fragment must never become a template.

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
Ranks come from the `ENTRIES` table; **suits** come from the `SUIT_ENTRIES`
table, cut with the `simulator` profile from spin BOARD slots. The tool prints a
cross-frame leave-one-frame-out check so regressions are visible.

To finish the suit set (`diamonds`, `spades`): capture a live maximized spin
frame with those suits on the **community board** (not hero), add rows to
`SUIT_ENTRIES` with the board rect (`BRD1`/`BRD2`/`BRD3`) and the suit, and
re-run. A second clubs/hearts board frame would add cross-frame validation.
Hero hole-card suits need colour (which this port lacks) or clearer frames; for
now the reader reads hero ranks and safely rejects the suit it cannot isolate.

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
