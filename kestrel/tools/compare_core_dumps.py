#!/usr/bin/env python3
"""Compare the C++ core's values with the Rust port's on the same vectors.

  compare_core_dumps.py cpp.json rust.json [--tol 0]   (exits 1 if any value differs by more than --tol)

The dumps come from kestrel_core_dump (C++) and core_check --dump (Rust). For each kind of value it prints how many
there are, how many are bit-identical, the largest absolute difference and, for the float32 values, the largest
difference in units in the last place.
"""

import json
import math
import struct
import sys

F32 = {"feat", "strength", "logits", "value", "rules", "targets"}


def ulps(a: float, b: float) -> int:
    """Distance between two float32 values in units in the last place."""

    def key(x: float) -> int:
        i = struct.unpack("<i", struct.pack("<f", x))[0]
        return i if i >= 0 else -(i & 0x7FFFFFFF)

    return abs(key(a) - key(b))


def main() -> int:
    args = sys.argv[1:]
    tol = 0.0
    if "--tol" in args:
        k = args.index("--tol")
        tol = float(args[k + 1])
        del args[k : k + 2]
    if len(args) != 2:
        print(__doc__)
        return 2
    with open(args[0]) as f:
        a = json.load(f)
    with open(args[1]) as f:
        b = json.load(f)
    ok = True
    print(f"{'values':<10} {'count':>8} {'identical':>10} {'max abs diff':>13} {'max ulps':>9}")
    for key in a:
        x, y = a[key], b.get(key)
        if y is None or len(x) != len(y):
            print(f"{key:<10} count differs: C++ {len(x)}, Rust {None if y is None else len(y)}")
            ok = False
            continue
        same = sum(1 for p, q in zip(x, y) if p == q or (math.isnan(p) and math.isnan(q)))
        diff = max((abs(p - q) for p, q in zip(x, y)), default=0.0)
        u = max((ulps(p, q) for p, q in zip(x, y)), default=0) if key in F32 else "-"
        print(f"{key:<10} {len(x):>8} {same:>10} {diff:>13.3e} {u:>9}")
        ok = ok and diff <= tol
    print("same within tolerance" if ok else f"DIFFERENT (tolerance {tol})")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
