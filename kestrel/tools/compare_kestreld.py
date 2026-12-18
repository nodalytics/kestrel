"""kestreld's command line, the C++ against the Rust: every subcommand other than serve and mcp (compare_servers.py
covers those) and play's sessions (compare_sessions.sh). That is list, check, connectors, models, luck, db, play's
refusals, serve's option errors, start and the double-click.

Each binary is copied in turn to the same place in a release layout (OUT/inst/bin/kestreld beside
OUT/inst/share/kestrel), with the same HOME, config and data folders. Each case's exit status, stdout and stderr are
then compared: a JSON line parsed, the scratch path replaced by <OUT>.
  compare_kestreld.py --cpp KESTRELD --rust RUST_KESTRELD --out DIR --models-fixtures DIR [--sessions DIR...]
--models-fixtures is a folder written by models_fixtures.py; --sessions are session folders with hands.jsonl (from
compare_sessions.sh), for luck and db import.
"""

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
from pathlib import Path

K = Path(__file__).resolve().parent.parent

ap = argparse.ArgumentParser()
ap.add_argument("--cpp", required=True)
ap.add_argument("--rust", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--models-fixtures", required=True)
ap.add_argument("--sessions", nargs="*", default=[])
args = ap.parse_args()
OUT = Path(args.out).resolve()
INST = OUT / "inst"
HOME = OUT / "home"
MF = Path(args.models_fixtures).resolve()
PLAN = json.load(open(MF / "plan.json"))

# differences in wording only: each library phrases the error its own way
KNOWN = {
    "connectors add bad yaml": "yaml-cpp's and yaml-rust2's syntax errors",
    "check bad yaml": "yaml-cpp's and yaml-rust2's syntax errors",
    "list broken": "yaml-cpp's and yaml-rust2's syntax errors",
    "luck missing dir": "std::filesystem's and Rust's wording of a missing folder",
    "luck bad line": "nlohmann's and serde_json's parse errors",
}


def setup():
    for d in (INST, HOME):
        if d.exists():
            shutil.rmtree(d)
    share = INST / "share" / "kestrel"
    (INST / "bin").mkdir(parents=True)
    shutil.copytree(K / "connectors", share / "connectors", ignore=shutil.ignore_patterns("src", "include", "*.cpp"))
    (share / "web").mkdir(parents=True)
    for d in (".config/kestrel/connectors", ".local/share/kestrel"):
        (HOME / d).mkdir(parents=True)
    bad = OUT / "broken"
    if bad.exists():
        shutil.rmtree(bad)
    bad.mkdir()
    (bad / "bad.yaml").write_text("name: [unclosed\n")
    (bad / "nocodec.yaml").write_text("name: x\nplayers: 2\n")
    shutil.copy(K / "connectors" / "testplatform.yaml", bad / "good.yaml")
    luck = OUT / "lucky"
    if luck.exists():
        shutil.rmtree(luck)
    luck.mkdir()
    (luck / "hands.jsonl").write_text('{"type": "hand"}\nnot json\n')


def run(bin_, argv, stdin=None, env_extra=None, timeout=600):
    env = dict(
        os.environ, HOME=str(HOME), XDG_CONFIG_HOME=str(HOME / ".config"), XDG_DATA_HOME=str(HOME / ".local/share")
    )
    env.pop("KESTREL_PACK", None)
    env.pop("KESTREL_PUBLIC_HOSTS", None)
    env.update(env_extra or {})
    r = subprocess.run([str(bin_)] + argv, capture_output=True, text=True, timeout=timeout, env=env, input=stdin)
    return {"rc": r.returncode, "out": norm(r.stdout), "err": norm(r.stderr)}


MASK = {}  # other text that differs by run (a free port), and what replaces it


def norm(text):
    lines = []
    text = text.replace(str(OUT), "<OUT>")
    for k, v in MASK.items():
        text = text.replace(k, v)
    for x in text.splitlines():
        head, sep, tail = x.partition(": {")
        if sep:
            try:
                lines.append([head, json.loads("{" + tail)])
                continue
            except ValueError:
                pass
        if x.startswith("{"):
            try:
                lines.append(json.loads(x))
                continue
            except ValueError:
                pass
        lines.append(x)
    return lines


def cases(bin_):
    rec = {}
    conn = K / "connectors"
    mine = OUT / "mine.yaml"
    mine.write_text((conn / "testplatform.yaml").read_text().replace("name: testplatform", "name: mine"))

    def c(name, argv, **kw):
        rec[name] = run(bin_, argv, **kw)

    c("usage one word", ["bogus"])
    c("usage check alone", ["check"])
    c("usage unknown command", ["bogus", str(conn / "slumbot.yaml")])
    c("list shipped", ["list", str(conn)])
    c("list default", ["list"])
    c("list broken", ["list", str(OUT / "broken")])
    c("list missing", ["list", str(OUT / "nowhere")])
    for f in sorted(conn.glob("*.yaml")):
        c(f"check {f.name}", ["check", str(f)])
    c("check bad yaml", ["check", str(OUT / "broken" / "bad.yaml")])
    c("check no codec", ["check", str(OUT / "broken" / "nocodec.yaml")])
    c("check missing", ["check", str(OUT / "nowhere.yaml")])

    c("connectors list", ["connectors"])
    c("connectors add", ["connectors", "add", str(mine)])
    c("connectors add again", ["connectors", "add", str(mine)])
    c("connectors add replace", ["connectors", "add", str(mine), "--replace"])
    c("connectors add bad flag", ["connectors", "add", str(mine), "--force"])
    c("connectors add shipped name", ["connectors", "add", str(conn / "testplatform.yaml")])
    c("connectors add bad yaml", ["connectors", "add", str(OUT / "broken" / "bad.yaml")])
    c("connectors add missing", ["connectors", "add", str(OUT / "nowhere.yaml")])
    c("connectors list after add", ["connectors", "list"])
    c("connectors list extra", ["connectors", "list", "x"])
    c("connectors remove", ["connectors", "remove", "mine"])
    c("connectors remove again", ["connectors", "remove", "mine"])
    c("connectors remove shipped", ["connectors", "remove", "testplatform"])
    c("connectors unknown", ["connectors", "frob"])

    for d in PLAN["list"]:
        c(f"models list {Path(d).name}", ["models", "list", "--dir", d])
        if Path(d).is_dir():
            for m in sorted(os.listdir(d)):
                c(f"models verify {m}", ["models", "verify", m, "--dir", d])
    c("models verify missing", ["models", "verify", "nothing", "--dir", PLAN["list"][0]])
    dest = OUT / "models-dest"
    if dest.exists():
        shutil.rmtree(dest)
    for p in PLAN["install"]:
        c(f"models install {Path(p).name}", ["models", "install", p, "--dir", str(dest)])
    c("models list installed", ["models", "list", "--dir", str(dest)])
    c("models default", ["models"])
    c("models install nothing", ["models", "install"])
    c("models unknown", ["models", "frob", "x"])

    c("luck usage", ["luck"])
    c("luck no hands", ["luck", str(OUT / "broken")])
    c("luck missing dir", ["luck", str(OUT / "nowhere")])
    c("luck bad line", ["luck", str(OUT / "lucky")])
    c("luck big not a number", ["luck", "--big", "x", str(OUT / "broken")])
    if args.sessions:
        c("luck sessions", ["luck"] + args.sessions)
        c("luck one", ["luck", args.sessions[0], "--big", "50", "--stack", "10000"])

    db = OUT / "k.db"
    for p in OUT.glob("k.db*"):
        p.unlink()
    c("db stats empty", ["db", "--db", str(db), "stats"])
    c("db unknown", ["db", "--db", str(db), "frob"])
    c("db import nothing", ["db", "--db", str(db), "import"])
    c("db bad path", ["db", "--db", str(OUT / "broken"), "stats"])
    if args.sessions:
        c("db import", ["db", "--db", str(db), "import"] + args.sessions)
        c("db import again", ["db", "--db", str(db), "import"] + args.sessions)
        c("db import parent", ["db", "--db", str(db), "import", str(Path(args.sessions[0]).parent)])
        c("db stats", ["db", "--db", str(db), "stats"])
        c("db sessions", ["db", "--db", str(db), "sessions"])
        c("db collusion", ["db", "--db", str(db), "collusion"])
        c("db collusion connector", ["db", "--db", str(db), "collusion", "testplatform"])

    slum, tp = str(conn / "slumbot.yaml"), str(conn / "testplatform.yaml")
    play = OUT / "play"
    c("play no out", ["play", slum, "--hands", "5"])
    c("play hands not a number", ["play", slum, "--hands", "x", "--out", str(play)])
    c("play hands prefix", ["play", slum, "--hands", "5x", "--out", str(play), "--pack", str(OUT / "nopack")])
    c("play bad option", ["play", slum, "--frob", "1", "--out", str(play)])
    c("play nine needs model", ["play", tp, "--out", str(play), "--db", "off"])
    c(
        "play nine bad solver",
        ["play", tp, "--out", str(play), "--model", "x", "--solver", "kestrel-river", "--db", "off"],
    )
    c(
        "play nine missing model",
        ["play", tp, "--out", str(play), "--model", str(OUT / "nomodel"), "--pack", str(OUT / "nopack"), "--db", "off"],
    )
    c("play hu bad model", ["play", slum, "--out", str(play), "--model", "nm51", "--db", "off"])
    c("play hu bad solver", ["play", slum, "--out", str(play), "--solver", "search", "--db", "off"])
    c("play hu texassolver", ["play", slum, "--out", str(play), "--solver", "texassolver", "--db", "off"])
    c("play hu no pack", ["play", slum, "--out", str(play), "--pack", str(OUT / "nopack"), "--db", "off"])
    c(
        "play seed negative",
        ["play", slum, "--out", str(play), "--seed", "-1", "--pack", str(OUT / "nopack"), "--db", "off"],
    )

    c("serve port not a number", ["serve", "--port", "x"])
    c("serve bad edits", ["serve", "--connector-edits", "all"])
    c("serve unknown option", ["serve", "--frob", "1"])
    c("serve salt not a number", ["serve", "--salt", "x"])

    # the double-click and start: settings.json, the web app's absence, a port already taken
    st = HOME / ".config" / "kestrel" / "settings.json"
    c("launch no web", [])
    st.write_text('{"lan": "yes"}')
    c("start bad settings", ["start"])
    web = INST / "share" / "kestrel" / "web" / "index.html"
    web.write_text("<p>kestrel</p>\n")
    with socket.socket() as busy:
        busy.bind(("127.0.0.1", 0))
        busy.listen()
        port = busy.getsockname()[1]
        MASK[f"port {port} "] = "port <PORT> "
        st.write_text(json.dumps({"lan": False, "port": port, "ws_port": 0, "tcp_port": 0, "db": False}))
        c("start port taken", ["start"])
        c("launch port taken", [])
        st.write_text(
            json.dumps(
                {"lan": False, "port": port, "ws_port": 0, "tcp_port": 0, "db": False, "search_samples": 9, "pack": ""}
            )
        )
        c("start settings clamp", ["start"])
    st.unlink()
    web.unlink()
    return rec


def side(name, bin_):
    setup()
    shutil.copy(bin_, INST / "bin" / "kestreld")
    return cases(INST / "bin" / "kestreld")


OUT.mkdir(parents=True, exist_ok=True)
cpp = side("cpp", args.cpp)
rust = side("rust", args.rust)
json.dump(cpp, open(OUT / "cpp.json", "w"), indent=1)
json.dump(rust, open(OUT / "rust.json", "w"), indent=1)
bad = 0
for name in cpp:
    if cpp[name] == rust.get(name):
        continue
    if name in KNOWN and cpp[name]["rc"] == rust[name]["rc"]:
        print(f"known {name}: {KNOWN[name]}")
        continue
    bad += 1
    print(f"DIFFER {name}:")
    for k in ("rc", "out", "err"):
        if cpp[name][k] != rust[name][k]:
            print(f"   {k}: {json.dumps(cpp[name][k])[:400]}")
            print(f"   {' ' * len(k)}  {json.dumps(rust[name][k])[:400]}")
print(f"{len(cpp)} cases, {bad} differ")
sys.exit(1 if bad else 0)
