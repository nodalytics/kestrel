"""The self-test and the check tools, the C++ against the Rust: every ctest case (CMakeLists.txt) plus
search_match, each run by both, their exit status and output compared line for line with the timings masked.
  compare_checks.py --cpp BUILD_DIR --rust TARGET_DIR --data DIR [--testdata DIR] [--only NAME...]
--data holds models/ninemax/<model> and blueprint/pack (KESTREL_DATA); --cpp holds kestrel_selftest and the rest;
--rust holds the Rust binaries of the same names.
"""

import argparse
import re
import subprocess
import sys
import time
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("--cpp", required=True)
ap.add_argument("--rust", required=True)
ap.add_argument("--data", required=True)
ap.add_argument("--testdata", default=str(Path(__file__).resolve().parent.parent / "testdata"))
ap.add_argument("--only", nargs="*", default=[])
args = ap.parse_args()
D, T = args.data, args.testdata
PACK = f"{D}/blueprint/pack"


def selftest(model, vectors=None, mined=None):
    a = ["kestrel_selftest", "--vectors", T, "--model", f"{D}/models/ninemax/{model}", "--pack", PACK]
    if vectors:
        a += ["--nine-max", f"{T}/{vectors}"]
    if mined:
        a += ["--mined", f"{T}/{mined}"]
    return a


CASES = {
    "selftest": selftest("nm17"),
    "selftest_pko": selftest("nm30", "vectors_nm30.json"),
    "selftest_default": selftest("nm51", "vectors_nm51.json"),
    "selftest_pro": selftest("nm51-pro", "vectors_nm51-pro.json"),
    "selftest_mined": selftest("nm51-pro", "vectors_nm51-pro-mined.json", "mined_rules_test.json"),
    "selftest_nm25_pro": selftest("nm25-pro", "vectors_nm25-pro.json"),
    "selftest_nm46_pro": selftest("nm46-pro", "vectors_nm46-pro.json"),
    "selftest_nm51_pro2": selftest("nm51-pro2", "vectors_nm51-pro2.json"),
    "selftest_nm46": selftest("nm46", "vectors_nm46.json"),
    "selftest_cash6": selftest("nm37", "vectors_nm37.json"),
    "hu_check": ["kestrel_hu_check", "--pack", PACK, "--resolve-iters", "30"],
    "play_rules_check": ["kestrel_play_rules_check"],
    "field_icm_check": ["kestrel_field_icm_check"],
    "behaviour_check": ["kestrel_behaviour_check", "--hands", "4000"],
    "search_check": ["kestrel_search_check", "--data", D, "--spots", "2", "--repeats", "4"],
    "search_match": [
        "kestrel_search_match",
        "--model",
        f"{D}/models/ninemax/nm25",
        "--pack",
        PACK,
        "--deals",
        "40",
        "--samples",
        "64",
    ],
    "resolve_check": [
        "kestrel_resolve_check",
        "--vectors",
        f"{T}/vectors_headsup_resolve.json",
        "--run",
        PACK,
        "--iters",
        "500",
    ],
    "selftest usage": ["kestrel_selftest", "--model", "x"],
    "hu_check usage": ["kestrel_hu_check"],
    "search_check usage": ["kestrel_search_check"],
    "search_check bad option": ["kestrel_search_check", "--frob", "1"],
    "resolve_check usage": ["kestrel_resolve_check", "--run", PACK],
}

# what differs by run: times, the threads a pool was given, and counts drawn from the OS's randomness
MASKS = [
    (re.compile(r"\[\d+\.\ds\]"), "[T]"),
    (re.compile(r"; \d+ ms$"), "; T ms"),
    (re.compile(r"mean \d+\.\d+ s per decision"), "mean T s per decision"),
    (re.compile(r'"ms_per_search": [\d.]+'), '"ms_per_search": T'),
    (re.compile(r'"threads": \d+'), '"threads": N'),
    # hu_check: each engine salts its off-tree mapping from the OS, so how many sizes reach two nodes varies per run
    (re.compile(r"\(\d+ bet sizes reach two or more nodes\)"), "(N bet sizes reach two or more nodes)"),
]


def norm(text):
    out = []
    for line in text.splitlines():
        for r, w in MASKS:
            line = r.sub(w, line)
        out.append(line)
    return out


def run(d, argv):
    t0 = time.time()
    r = subprocess.run([f"{d}/{argv[0]}"] + argv[1:], capture_output=True, text=True, timeout=3600)
    # search_match reports progress on stderr, a line per 200 deals, timed
    err = [x for x in norm(r.stderr) if not re.fullmatch(r"\d+ deals, \d+ s", x)]
    return {"rc": r.returncode, "out": norm(r.stdout), "err": err}, time.time() - t0


bad = 0
names = args.only or list(CASES)
for name in names:
    argv = CASES[name]
    c, tc = run(args.cpp, argv)
    r, tr = run(args.rust, argv)
    verdict = "PASS" if c["rc"] == 0 else f"exit {c['rc']}"
    if c == r:
        print(f"same    {name}: {verdict} ({len(c['out'])} lines; C++ {tc:.1f} s, Rust {tr:.1f} s)", flush=True)
        continue
    bad += 1
    print(f"DIFFER  {name}: C++ exit {c['rc']}, Rust exit {r['rc']} (C++ {tc:.1f} s, Rust {tr:.1f} s)", flush=True)
    for k in ("out", "err"):
        a, b = c[k], r[k]
        for i in range(max(len(a), len(b))):
            x = a[i] if i < len(a) else "<none>"
            y = b[i] if i < len(b) else "<none>"
            if x != y:
                print(f"   {k} line {i + 1}:\n     C++  {x}\n     Rust {y}")
                break
print(f"{len(names)} cases, {bad} differ")
sys.exit(1 if bad else 0)
