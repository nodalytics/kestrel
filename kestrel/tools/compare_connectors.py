"""Compare kestrel_connectors_dump with the Rust connectors_check: python3 compare_connectors.py CPP_DIR RUST_DIR,
each holding out.json (the dump) and the k.db and book.json it wrote. Exact: every value, every database row, the
book file read back. Clock times and the run's own folder are left out. Exit status 1 on any difference."""

import json
import sqlite3
import sys


def dump(d):
    def strip(v):
        if isinstance(v, dict):
            return {k: strip(x) for k, x in v.items() if k not in ("started", "ended", "recorded")}
        if isinstance(v, list):
            return [strip(x) for x in v]
        return v

    with open(f"{d}/out.json") as f:
        return strip(json.loads(f.read().replace(d, "<dir>")))


def db(d):
    c = sqlite3.connect(f"{d}/k.db")
    q = {
        "opponents": "select platform, player, hands, stats from opponents order by platform, player",
        "hands": "select session_id, seq, connector, hand, model, solver, result_bb, data from hands order by id",
        "spots": "select hand_id, model, street, pos, chose, vec from spots order by id",
        "sessions": "select id, kind, connector, model, solver, out_dir, summary from sessions order by id",
        "meta": "select key, value from meta order by key",
    }
    out = {}
    for name, sql in q.items():
        rows = []
        for r in c.execute(sql):
            r = list(r)
            for k, v in enumerate(r):
                if isinstance(v, str) and v.startswith(("{", "[")):
                    r[k] = json.loads(v)  # JSON text: the values, not the spelling
                elif isinstance(v, str):
                    r[k] = v.replace(d, "<dir>")
            rows.append(r)
        out[name] = rows
    return out


def count(v):
    if isinstance(v, dict):
        return sum(count(x) for x in v.values())
    if isinstance(v, list):
        return sum(count(x) for x in v)
    return int(isinstance(v, (int, float)) and not isinstance(v, bool))


def main():
    a_dir, b_dir = sys.argv[1].rstrip("/"), sys.argv[2].rstrip("/")
    a, b = dump(a_dir), dump(b_dir)
    bad = [k for k in sorted(set(a) | set(b)) if a.get(k) != b.get(k)]
    da, dbb = db(a_dir), db(b_dir)
    bad += [f"db.{k}" for k in da if da[k] != dbb[k]]
    with open(f"{a_dir}/book.json") as fa, open(f"{b_dir}/book.json") as fb:
        if json.load(fa) != json.load(fb):
            bad.append("book.json")
    rows = sum(len(v) for v in da.values())
    flagged = [r["pair"] for r in a.get("soft_play", []) if r["flagged"]]
    print(f"{len(a)} sections, {count(a)} numbers, {rows} database rows; flagged {flagged}; differ: {bad or 'none'}")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
