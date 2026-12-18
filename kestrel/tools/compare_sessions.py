"""Compare what a C++ session (kestreld play) and a Rust one (kestreld play) wrote: python3 compare_sessions.py CPP_DIR
RUST_DIR. Exact on hands.jsonl, summary.json, opponents.json, refused.jsonl and replay_errors.jsonl (parsed), and on
every database row; clock times and the run's own folder are left out. Exit status 1 on any difference."""

import json
import os
import sqlite3
import sys

TIMES = ("started", "ended", "recorded", "updated")


def lines(path):
    if not os.path.exists(path):
        return None
    with open(path) as f:
        return [json.loads(x) for x in f if x.strip()]


def whole(path):
    if not os.path.exists(path):
        return None
    with open(path) as f:
        return json.load(f)


def db(d):
    c = sqlite3.connect(f"{d}/k.db")
    out = {}
    for t in ("sessions", "hands", "spots", "opponents", "meta"):
        cols = [r[1] for r in c.execute(f"pragma table_info({t})") if r[1] not in TIMES]
        rows = []
        for r in c.execute(f"select {', '.join(cols)} from {t} order by rowid"):
            row = {}
            for k, v in zip(cols, r):
                if isinstance(v, str) and v.startswith(("{", "[")):
                    v = json.loads(v)  # JSON text: the values, not the spelling
                elif isinstance(v, str):
                    v = v.replace(d, "<dir>")
                row[k] = v
            rows.append(row)
        out[t] = rows
    return out


def main():
    a, b = sys.argv[1].rstrip("/"), sys.argv[2].rstrip("/")
    bad = []
    for name, read in (
        ("hands.jsonl", lines),
        ("summary.json", whole),
        ("opponents.json", whole),
        ("refused.jsonl", lines),
        ("replay_errors.jsonl", lines),
    ):
        x, y = read(f"{a}/{name}"), read(f"{b}/{name}")
        if x != y:
            bad.append(name)
    da, dbb = db(a), db(b)
    bad += [f"db.{t}" for t in da if da[t] != dbb[t]]
    hands = len(lines(f"{a}/hands.jsonl") or [])
    rows = sum(len(v) for v in da.values())
    print(f"{os.path.basename(a)}: {hands} hands, {rows} database rows; differ: {bad or 'none'}")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
