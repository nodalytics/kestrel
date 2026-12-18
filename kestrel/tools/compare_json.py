"""Compare two JSON files value by value: the same structure, the same strings and booleans, numbers equal within
--tol (0: identical). A key "throw" (an error message) need only be present on both sides: the two languages word
their parse errors differently. Exits 1 on any difference.

  python3 compare_json.py A.json B.json [--tol 0]
"""

import argparse
import json
import sys


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("a")
    ap.add_argument("b")
    ap.add_argument("--tol", type=float, default=0.0)
    ap.add_argument("--show", type=int, default=20)
    args = ap.parse_args()
    with open(args.a) as f:
        a = json.load(f)
    with open(args.b) as f:
        b = json.load(f)
    diffs: list[str] = []
    stats = {"numbers": 0, "identical": 0, "max_diff": 0.0}

    def walk(x, y, path: str) -> None:
        if isinstance(x, bool) or isinstance(y, bool) or x is None or y is None or isinstance(x, str):
            if x != y:
                diffs.append(f"{path}: {x!r} != {y!r}")
            return
        if isinstance(x, (int, float)) and isinstance(y, (int, float)):
            stats["numbers"] += 1
            d = abs(float(x) - float(y))
            stats["identical"] += d == 0
            stats["max_diff"] = max(stats["max_diff"], d)
            if d > args.tol:
                diffs.append(f"{path}: {x!r} != {y!r} (diff {d:.3e})")
            return
        if isinstance(x, list) and isinstance(y, list):
            if len(x) != len(y):
                diffs.append(f"{path}: length {len(x)} != {len(y)}")
            for k, (u, v) in enumerate(zip(x, y)):
                walk(u, v, f"{path}[{k}]")
            return
        if isinstance(x, dict) and isinstance(y, dict):
            if "throw" in x or "throw" in y:
                if ("throw" in x) != ("throw" in y):
                    diffs.append(f"{path}: {x} != {y}")
                return
            for k in sorted(set(x) | set(y)):
                if k not in x or k not in y:
                    diffs.append(f"{path}.{k}: only in {'a' if k in x else 'b'}")
                else:
                    walk(x[k], y[k], f"{path}.{k}")
            return
        diffs.append(f"{path}: {type(x).__name__} != {type(y).__name__}")

    walk(a, b, "")
    print(
        f"numbers {stats['numbers']}, identical {stats['identical']}, max diff {stats['max_diff']:.3e}; "
        f"differences {len(diffs)}"
    )
    for d in diffs[: args.show]:
        print("  " + d)
    return 1 if diffs else 0


if __name__ == "__main__":
    sys.exit(main())
