# VLM sidecar (reader + grounder)

A small HTTP service that holds a vision-language model (Qwen3-VL-8B) resident and answers two
questions about an ACR table frame:

- `POST /read {frame: <path>, calibration: <ref>}` → `{doc}` — the full table state in the shape
  Kestrel's `FrameState::parse` consumes (players/stacks/bets/in_hand, board, hole, pot+blinds,
  button).
- `POST /ground {frame: <path>, target: <phrase>}` → `{point: [x,y] | null}` — the pixel to click
  for a named button (e.g. `"the Fold button"`). Coordinates are already rescaled to frame pixels.
- `GET /health` → `{ready: bool}` — `false` while the model loads, so the connector fails closed
  instead of reading through an unready model.

It binds loopback only; the Kestrel desktop connector is its only client.

## Enable it in a connector

```yaml
reader:
  source: vlm                       # instead of the default template reader
  endpoint: http://127.0.0.1:8807
  calibration: catlin6max           # -> vlm/calibration/catlin6max.json
  timeout_ms: 8000
control:
  source: vlm
  endpoint: http://127.0.0.1:8807
```

`reader.source: vlm` / `control.source: vlm` require building Kestrel with
`--features vlm-reader`; without that feature a `vlm` source refuses to load (no silent fallback
to templates). The template reader stays configured alongside for money/card-field corroboration.

## Run it

```bash
scripts/vlm-setup.sh --port 8807 --device 2
```

This creates the venv, downloads the model, launches `serve.py`, and health-checks it. Idempotent.

## Author a calibration for a new table

Copy `calibration/catlin6max.json` and edit:

- `layout`: one `[seat_id, position_phrase, name_hint_or_null, [x0,y0,x1,y1]]` per seat. The box is
  a **coarse fractional crop** around the seat's name/stack area — stack AND folded-status are read
  from this crop, so it only has to isolate the seat from its neighbours (tolerant of window
  shifts). Use position-based ids (`seat_bl`, `seat_tc`, …); leave `name_hint` null unless a seat's
  player name is a stable disambiguator (it usually is not — opponents change per hand).
- `board_fr` / `hole_fr`: fractional crop of the community cards / hero hole cards (zoomed for the
  card read).
- `pos2id`: maps each position keyword the model may answer for the dealer button to a seat id.
- `sb` / `bb` / `ante`: the table stakes.

Prompts live in `prompts/read.md` and `prompts/ground.md` — `## key` headings; edit the wording to
retune without touching code.

## Test

```bash
python -m pytest vlm/test_sidecar.py -q
```

The shape test runs anywhere (pillow only). The accuracy / ground / health tests need the resident
model and the `.secrets` fixtures and skip automatically otherwise (lab only), the same way the OCR
numeric tests skip without tesseract.
