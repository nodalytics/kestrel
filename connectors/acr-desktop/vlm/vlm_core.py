"""VLM reader + grounder core logic — model-agnostic.

`read(frame, calibration, ask)` turns a table frame into the doc `FrameState::parse`
consumes. `ground(frame, target, point_fn)` returns the pixel point to click for a named
target. Both take the model call injected (`ask`/`point_fn`) so the logic is testable with
no model. Ported verbatim from the proven spike (M2 read / M3 ground); the per-table
calibration (seat layout + crop fractions) and the prompt wording live in sibling files
(`calibration/*.json`, `prompts/*.md`), not in code.
"""
import os
import re
import json
import tempfile

_HERE = os.path.dirname(os.path.abspath(__file__))
_PROMPT_CACHE = {}


def load_calibration(path):
    """Load a per-table calibration JSON (seat layout, crop fractions, blinds)."""
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def load_prompts(path):
    """Parse a prompt-pack markdown file: '## <key>' headings -> text until the next heading."""
    prompts, key, buf = {}, None, []
    with open(path, encoding="utf-8") as f:
        for line in f:
            if line.startswith("## "):
                if key is not None:
                    prompts[key] = "".join(buf).strip()
                key, buf = line[3:].strip().lower(), []
            elif key is not None:
                buf.append(line)
    if key is not None:
        prompts[key] = "".join(buf).strip()
    return prompts


def _read_prompts():
    if "read" not in _PROMPT_CACHE:
        _PROMPT_CACHE["read"] = load_prompts(os.path.join(_HERE, "prompts", "read.md"))
    return _PROMPT_CACHE["read"]


def money(ans):
    if ans is None:
        return None
    a = ans.strip().lower()
    if a.startswith(("none", "no ", "no.", "n/a", "-")) or a in ("none", "no", "", "0", "$0"):
        return None
    # Prefer a $-anchored amount so a stray leading label number ("seat 3: $12.50" -> 12.50, not 3)
    # never wins over the real chip value. Allow thousands commas. Fall back to the first bare number
    # only when no $ is present. Corroboration in Rust still cross-checks this against the template.
    m = re.search(r"\$\s*(\d[\d,]*(?:\.\d+)?)", a) or re.search(r"(\d[\d,]*(?:\.\d+)?)", a)
    return float(m.group(1).replace(",", "")) if m else None


def yes(ans):
    return bool(ans) and ans.strip().lower().startswith("y")


def cards(ans):
    if ans is None or ans.strip().lower().startswith("none"):
        return []
    out = []
    for tok in re.findall(r"\b(10|[2-9]|[jqka]|t)\s*([hdcs])\b", ans.strip().lower()):
        r = "T" if tok[0] == "10" else tok[0].upper() if tok[0] in "jqka" else tok[0]
        out.append(f"{r}{tok[1]}")
    return out


def zoom_crop(img, box, scale, out):
    from PIL import Image

    w, h = img.size
    x0, y0, x1, y1 = (int(box[0] * w), int(box[1] * h), int(box[2] * w), int(box[3] * h))
    c = img.crop((x0, y0, x1, y1))
    c = c.resize((max(1, int(c.width * scale)), max(1, int(c.height * scale))), Image.LANCZOS)
    c.save(out)
    return out


def parse_point(text):
    """Extract [x, y] from a model reply ({"x":..,"y":..} or [x, y]); None if absent/null."""
    m = re.search(r"\{[^{}]*\}", text)
    if m:
        try:
            d = json.loads(m.group(0))
            x, y = d.get("x"), d.get("y")
            if isinstance(x, (int, float)) and isinstance(y, (int, float)):
                return [float(x), float(y)]
        except Exception:
            pass
    m = re.search(r"[\[\(]\s*(-?\d+\.?\d*)\s*,\s*(-?\d+\.?\d*)\s*[\]\)]", text)
    if m:
        return [float(m.group(1)), float(m.group(2))]
    return None


def rescale_point(p, w, h):
    """Convert a model point on the 0-1000 grid to frame pixels, clamped to the frame.

    This is the SINGLE place the 0-1000 -> pixel conversion happens (the ground prompt asks for a
    0-1000 grid; the Rust client never rescales). Money-safety for the control path:
    - A reply clearly OUTSIDE the 0-1000 grid is a protocol mismatch (e.g. a model/prompt that
      returns pixels) -> return None (the connector then falls back to geometry or abstains) rather
      than clamp-and-misclick at an edge.
    - A small rounding overflow is clamped into the grid, and the resulting pixel is clamped to
      [0, w-1] x [0, h-1], so a stray reply can never produce an off-screen click.

    `p` is [x, y] (from parse_point) or None.
    """
    if p is None:
        return None
    x, y = p[0], p[1]
    if not (-1.0 <= x <= 1001.0 and -1.0 <= y <= 1001.0):
        return None  # outside the 0-1000 grid by more than rounding -> reject
    cx = min(1000.0, max(0.0, x))
    cy = min(1000.0, max(0.0, y))
    px = min(w - 1, max(0, int(round(cx / 1000.0 * w))))
    py = min(h - 1, max(0, int(round(cy / 1000.0 * h))))
    return [px, py]


def read(frame, calibration, ask):
    """Read a table frame into the FrameState doc. `ask(image_path, question) -> str`."""
    from PIL import Image

    pr = _read_prompts()
    img = Image.open(frame).convert("RGB")
    tmp = tempfile.mkdtemp(prefix="vlmcore_")
    pos2id = calibration["pos2id"]
    boardz = zoom_crop(img, tuple(calibration["board_fr"]),
                       calibration.get("board_scale", 2.2), os.path.join(tmp, "board.png"))
    holez = zoom_crop(img, tuple(calibration["hole_fr"]),
                      calibration.get("hole_scale", 2.2), os.path.join(tmp, "hole.png"))
    seat_scale = calibration.get("seat_scale", 2.0)

    players = []
    for entry in calibration["layout"]:
        sid, pos, name, box = entry[0], entry[1], entry[2], entry[3]
        who = f"{pos} seat" + (f" (player {name})" if name else "")
        seatz = zoom_crop(img, tuple(box), seat_scale, os.path.join(tmp, f"seat_{sid}.png"))
        # Stack AND folded-status read from the seat's OWN crop: isolating the seat removes the
        # neighbour-confusion a full-frame positional query suffers (e.g. bottom-left vs
        # bottom-center). Only the bet (chips out on the felt, not in the seat box) stays global.
        players.append({
            "id": sid,
            "stack": money(ask(seatz, pr["stack"])),
            "bet": money(ask(frame, pr["bet"].format(who=who))),
            "in_hand": (not yes(ask(seatz, pr["fold"]))),
        })
    pot = money(ask(frame, pr["pot"]))
    bk = (ask(frame, pr["button"]) or "").strip().lower()
    bk = next((k for k in pos2id if k in bk), None)
    return {
        "you": None,
        "table": calibration.get("table", "cash"),
        "players": players,
        "board": cards(ask(boardz, pr["board"])),
        "hole": cards(ask(holez, pr["hole"])),
        "numbers": {
            "pot": {"value": pot},
            "sb": {"value": calibration.get("sb", 0.01)},
            "bb": {"value": calibration.get("bb", 0.02)},
            "ante": {"value": calibration.get("ante", 0.0)},
        },
        "button": pos2id.get(bk),
    }


def ground(frame, target, point_fn):
    """Return the pixel [x, y] to click for a named target, or None. `point_fn(path, q)->[x,y]|None`."""
    return point_fn(frame, target)
