"""The REST server, its gateways and MCP, the C++ (kestreld serve) against the Rust (kestreld serve).

Each side is started in the same scratch folder, with the same options, access token and seeded test platforms. It then
answers the same requests:
- every route, with malformed input;
- the host, origin and token checks, from this computer and from the network;
- the static files;
- sessions on two platforms, and practice tables (watched, a match, a human seat);
- the event stream;
- the WebSocket and TCP gateways, and MCP over stdio.

Responses are compared parsed: status, the headers that matter, and the body.
  compare_servers.py --cpp KESTRELD --rust RUST_KESTRELD --out DIR --models DIR --pack DIR [--spots FILE --hu FILE]
Run it with a Python that has pokerkit and websockets 14.1. Ports 8811 to 8815 must be free. Exit status: 0 when
everything matches.
"""

import argparse
import http.client
import json
import os
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

PORT, WS, TCP, ACPC, NINE = 8811, 8812, 8813, 8814, 8815
PUBLIC = "kestrel.example"
TOKEN = "0123456789abcdef0123456789abcdef01234567"
K = Path(__file__).resolve().parent.parent
TIME_KEYS = {
    "recorded",
    "time",
    "started",
    "ended",
    "start",
    "end",
    "elapsed",
    "elapsed_s",
    "seconds",
    "ms",
    "created",
    "ts",
}

ap = argparse.ArgumentParser()
ap.add_argument("--cpp", required=True)
ap.add_argument("--rust", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--models", required=True)
ap.add_argument("--pack", required=True)
ap.add_argument("--spots", help="9-max spots (kestrel_spot_dump --make)")
ap.add_argument("--hu", help="heads-up spots (kestrel_hu_dump --make)")
ap.add_argument("--only", help="run only the steps whose names start with this")
args = ap.parse_args()
OUT = Path(args.out).resolve()
RUN = OUT / "run"


def card(c):
    return "23456789TJQKA"[c >> 2] + "cdhs"[c & 3]


def parse(b, ctype):
    if "json" in ctype:
        try:
            return json.loads(b)
        except ValueError:
            pass
    return b.decode("utf-8", "replace")


def req(method, path, body=None, headers=None, host=None, ctype="application/json", raw=None, addr="127.0.0.1"):
    c = http.client.HTTPConnection(addr, PORT, timeout=600)
    h = {"Host": host or f"127.0.0.1:{PORT}"}
    data = None
    if body is not None or raw is not None:
        data = raw if raw is not None else json.dumps(body).encode()
        if ctype:
            h["Content-Type"] = ctype
    h.update(headers or {})
    c.request(method, path, body=data, headers=h)
    r = c.getresponse()
    b = r.read()
    c.close()
    keep = {k: r.getheader(k) for k in ("Content-Type", "Location", "Set-Cookie", "Cache-Control") if r.getheader(k)}
    return {"status": r.status, "headers": keep, "body": parse(b, r.getheader("Content-Type") or "")}


def raw(head, body=b"", addr="127.0.0.1"):
    """a hand-written request (Connection: close): the status and the body"""
    s = socket.create_connection((addr, PORT), timeout=30)
    s.sendall(head.replace("\n", "\r\n").encode() + body)
    buf = b""
    while True:
        try:
            d = s.recv(65536)
        except OSError:
            break
        if not d:
            break
        buf += d
    s.close()
    first, _, rest = buf.partition(b"\r\n")
    return {"status": first.decode()[9:12], "body": rest.partition(b"\r\n\r\n")[2].decode("utf-8", "replace")}


def chunks(*parts):
    """a chunked body of these pieces"""
    return b"".join(b"%x\r\n%s\r\n" % (len(x), x) for x in parts) + b"0\r\n\r\n"


def wait_table(tid, limit=900):
    t0 = time.time()
    while time.time() - t0 < limit:
        s = req("GET", f"/v1/sessions/{tid}")["body"]
        if s.get("status") in ("finished", "stopped", "failed"):
            return
        time.sleep(0.2)
    raise SystemExit(f"table {tid} did not finish")


def platform(script, port, pargs, log):
    code = (
        "import random, runpy, sys; random.seed(1); sys.path.insert(0, sys.argv[1]); "
        "sys.argv = [sys.argv[2], '--port', sys.argv[3]] + sys.argv[4].split(); "
        "runpy.run_path(sys.argv[0], run_name='__main__')"
    )
    p = subprocess.Popen(
        [sys.executable, "-c", code, str(K / "testplatform"), str(K / script), str(port), pargs],
        stdout=open(log, "w"),
        stderr=subprocess.STDOUT,
    )
    for _ in range(100):
        with socket.socket() as s:
            if s.connect_ex(("127.0.0.1", port)) == 0:
                return p
        time.sleep(0.1)
    p.kill()
    raise SystemExit(f"platform {script} did not start")


def ws_session(msgs, origin=None):
    from websockets.sync.client import connect

    out = []
    hdr = {"Origin": origin} if origin else None
    try:
        with connect(f"ws://127.0.0.1:{WS}/", additional_headers=hdr, open_timeout=10) as w:
            for m, n in msgs:
                w.send(m)
                for _ in range(n):
                    out.append(json.loads(w.recv(timeout=120)))
    except Exception as e:  # a refused origin: the close code is the answer
        out.append({"closed": getattr(getattr(e, "rcvd", None), "code", type(e).__name__)})
    return out


def tcp_session(lines, wait_replies):
    s = socket.create_connection(("127.0.0.1", TCP), timeout=120)
    s.sendall("".join(x + "\n" for x in lines).encode())
    buf = b""
    while buf.count(b"\n") < wait_replies:
        d = s.recv(65536)
        if not d:
            break
        buf += d
    s.close()
    return [json.loads(x) for x in buf.decode().splitlines() if x]


def events_from(start, until_seq):
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=60)
    c.request("GET", f"/v1/events?from={start}", headers={"Host": f"127.0.0.1:{PORT}"})
    r = c.getresponse()
    got, cur = [], {}
    while True:
        line = r.readline().decode()
        if line.startswith("id: "):
            cur["id"] = int(line[4:])
        elif line.startswith("data: "):
            cur["data"] = json.loads(line[6:])
        elif line in ("\n", "\r\n") and cur:
            got.append(cur)
            if cur.get("id", 0) >= until_seq:
                break
            cur = {}
        elif not line:
            break
    c.close()
    return {"status": r.status, "type": r.getheader("Content-Type"), "events": got}


def battery(bin_, side):
    """every request, in order; returns {step: answer}"""
    rec = {}
    lan = []

    def step(name, fn):
        if args.only and not name.startswith(args.only):
            return
        print(f"  {side} {time.strftime('%H:%M:%S')} {name}", file=sys.stderr, flush=True)
        try:
            rec[name] = fn()
        except Exception as e:
            rec[name] = {"exception": f"{type(e).__name__}: {e}"}

    G = lambda p, **kw: lambda: req("GET", p, **kw)  # noqa: E731
    P = lambda p, b, **kw: lambda: req("POST", p, b, **kw)  # noqa: E731
    D = lambda p, **kw: lambda: req("DELETE", p, **kw)  # noqa: E731

    # the basics, routing and the static files
    step("health", G("/v1/health"))
    step("head health", lambda: req("HEAD", "/v1/health"))
    step("engines", G("/v1/engines"))
    step("network", G("/v1/network"))
    links = rec.get("network", {}).get("body", {}).get("links", []) if isinstance(rec.get("network"), dict) else []
    lan = [u.split("//")[1].split(":")[0] for u in links]
    step("unknown route", G("/v1/nothing"))
    step("wrong method", P("/v1/health", {}))
    step("static /", G("/"))
    step("static dir no slash", G("/sub"))
    step("static dir", G("/sub/"))
    step("static decoded name", G("/a%20b.txt"))
    step("static css", G("/assets/site.css"))
    step("static svg", G("/assets/x.svg"))
    step("static missing", G("/missing.html"))
    step("static escape", G("/../etc/passwd"))
    step("static escape encoded", G("/%2e%2e/%2e%2e/etc/passwd"))
    step("static backslash", G("/sub%5cindex.html"))
    step("head static", lambda: req("HEAD", "/"))
    step("query decoding", G("/v1/opponents?platform=a%20b&platform=c&player=x+y"))

    # the checks
    step("host unknown", G("/v1/health", host=f"evil.example:{PORT}"))
    step("host localhost", G("/v1/health", host=f"localhost:{PORT}"))
    step("host no port", G("/v1/health", host="127.0.0.1"))
    step("post not json", P("/v1/icm", None, raw=b"{}", ctype="text/plain"))
    step("post no type", P("/v1/icm", None, raw=b"{}", ctype=None))
    step("origin cross", P("/v1/icm", {"stacks": [1], "payouts": [1]}, headers={"Origin": "http://evil.example"}))
    step("origin own", P("/v1/icm", {"stacks": [1], "payouts": [1]}, headers={"Origin": f"http://127.0.0.1:{PORT}"}))
    step("delete cross", D("/v1/sessions/1", headers={"Origin": "http://evil.example"}))
    step("public no token", G("/v1/health", host=PUBLIC))
    step("public token", G("/v1/health", host=PUBLIC, headers={"X-Kestrel-Token": TOKEN}))
    step(
        "public http origin",
        P(
            "/v1/icm",
            {"stacks": [1], "payouts": [1]},
            host=PUBLIC,
            headers={"X-Kestrel-Token": TOKEN, "Origin": f"http://{PUBLIC}"},
        ),
    )
    step(
        "public https origin",
        P(
            "/v1/icm",
            {"stacks": [1], "payouts": [1]},
            host=PUBLIC,
            headers={"X-Kestrel-Token": TOKEN, "Origin": f"https://{PUBLIC}"},
        ),
    )
    step("public token link", G(f"/v1/health?token={TOKEN}", host=PUBLIC))
    step("public shutdown", P("/v1/admin/shutdown", {}, host=PUBLIC, headers={"X-Kestrel-Token": TOKEN}))
    step("public network", G("/v1/network", host=PUBLIC, headers={"X-Kestrel-Token": TOKEN}))
    if lan:
        ip = lan[0]
        H = f"{ip}:{PORT}"
        step("lan no token", G("/v1/health", addr=ip, host=H))
        step("lan wrong token", G("/v1/health?token=abc", addr=ip, host=H))
        step("lan short token", G("/v1/health", addr=ip, host=H, headers={"X-Kestrel-Token": TOKEN[:-1]}))
        step("lan token link", G(f"/v1/sub/?token={TOKEN}&x=1", addr=ip, host=H))
        step("lan header", G("/v1/health", addr=ip, host=H, headers={"X-Kestrel-Token": TOKEN}))
        step("lan cookie", G("/v1/health", addr=ip, host=H, headers={"Cookie": f"a=b; kestrel_token={TOKEN}; c=d"}))
        step("lan network", G("/v1/network", addr=ip, host=H, headers={"X-Kestrel-Token": TOKEN}))
        step("lan shutdown", P("/v1/admin/shutdown", {}, addr=ip, host=H, headers={"X-Kestrel-Token": TOKEN}))
        step(
            "lan add connector", P("/v1/connectors", {"text": "x"}, addr=ip, host=H, headers={"X-Kestrel-Token": TOKEN})
        )
        step("lan host on loopback", G("/v1/health", host=H))

    # request bodies: past 16 MB refused before reading, a refused request's body never read
    H0 = f"Host: 127.0.0.1:{PORT}\nContent-Type: application/json\nConnection: close\n"
    step("body huge", lambda: raw(f"POST /v1/icm HTTP/1.1\n{H0}Content-Length: 99999999999\n\n"))
    step("body negative", lambda: raw(f"POST /v1/icm HTTP/1.1\n{H0}Content-Length: -1\n\n"))
    step("body limit", lambda: raw(f"POST /v1/icm HTTP/1.1\n{H0}Content-Length: {(16 << 20) + 1}\n\n"))
    step(
        "body chunked",
        lambda: raw(
            f"POST /v1/icm HTTP/1.1\n{H0}Transfer-Encoding: chunked\n\n",
            chunks(b'{"stack', b's": [2, 1], "payouts": [1]}'),
        ),
    )
    step(
        "body chunk overflow",
        lambda: raw(
            f"POST /v1/icm HTTP/1.1\n{H0}Transfer-Encoding: chunked\n\n",
            chunks(b'{"stacks": [1], "payouts": [1]}')[:-5] + b"ffffffffffffffff\r\nxx",
        ),
    )
    step("body bad length", lambda: raw(f"POST /v1/icm HTTP/1.1\n{H0}Content-Length: abc\n\n"))
    step(
        "body refused host",
        lambda: raw(
            "POST /v1/icm HTTP/1.1\nHost: evil.example\nContent-Type: application/json\n"
            "Connection: close\nContent-Length: 99999999999\n\n"
        ),
    )

    # ICM
    for name, b in [
        ("icm mh", {"stacks": [30, 20, 10, 5], "payouts": [0.5, 0.3, 0.2]}),
        ("icm mw", {"stacks": [30, 20, 10, 5], "payouts": [0.5, 0.3, 0.2], "model": "mw"}),
        ("icm bad model", {"stacks": [1, 2], "payouts": [1], "model": "x"}),
        ("icm too many", {"stacks": [1] * 21, "payouts": [1]}),
        ("icm none", {"stacks": [], "payouts": [1]}),
        ("icm stacks string", {"stacks": "1,2", "payouts": [1]}),
        ("icm stack string", {"stacks": [1, "2"], "payouts": [1]}),
        ("icm stack bool", {"stacks": [1, True], "payouts": [1]}),
        ("icm no payouts", {"stacks": [1, 2]}),
        ("icm model number", {"stacks": [1, 2], "payouts": [1], "model": 3}),
        ("icm array", [1, 2]),
        ("icm zero stacks", {"stacks": [0, 0], "payouts": [1]}),
        ("icm negative", {"stacks": [-1, 2], "payouts": [1]}),
    ]:
        step(name, P("/v1/icm", b))
    step("icm bad json", P("/v1/icm", None, raw=b'{"stacks": [1,'))

    # decide
    for name, b in [
        ("decide no game", {}),
        ("decide game x", {"game": "x"}),
        ("decide game number", {"game": 3}),
        ("decide hu hole string", {"game": "headsup", "hole": "AsKd", "action": ""}),
        ("decide hu big string", {"game": "headsup", "big": "x", "hole": ["As", "Kd"]}),
        ("decide hu bad card", {"game": "headsup", "hole": ["Ax", "Kd"], "action": ""}),
        ("decide hu not turn", {"game": "headsup", "hole": ["As", "Kd"], "action": "", "pos": 0}),
        ("decide hu", {"game": "headsup", "hole": ["As", "Kd"], "action": "", "pos": 1}),
        ("decide hu solver bad", {"game": "headsup", "hole": ["As", "Kd"], "action": "", "pos": 1, "solver": "nope"}),
        ("decide nm no model", {"game": "ninemax", "model": "nope"}),
        ("decide nm empty", {"game": "ninemax"}),
        ("decide nm solver bad", {"game": "ninemax", "solver": "kestrel-river"}),
        ("decide nm players", {"game": "ninemax", "players": 5}),
    ]:
        step(name, P("/v1/decide", b))
    step("decide bad json", P("/v1/decide", None, raw=b"nope"))
    if args.spots:
        for k, sp in enumerate(json.load(open(args.spots))[:40]):
            sp = dict(sp, game="ninemax", model="nm51")
            step(f"decide nm {k}", P("/v1/decide", sp))
            if k < 3:
                step(f"decide nm30 {k}", P("/v1/decide", dict(sp, model="nm30")))
    if args.hu:
        for k, h in enumerate(json.load(open(args.hu))[:40]):
            b = {
                "game": "headsup",
                "action": h["acpc"],
                "pos": h["me"],
                "hole": [card(c) for c in h["hole"]],
                "board": [card(c) for c in h["board"]],
            }
            step(f"decide hu {k}", P("/v1/decide", b))
            if k < 4:
                step(f"decide hu river {k}", P("/v1/decide", dict(b, solver="kestrel-river")))

    # connectors
    step("connectors", G("/v1/connectors"))
    step("connectors reload", P("/v1/connectors/reload", {}))
    mine = (K / "connectors" / "testplatform.yaml").read_text().replace("name: testplatform", "name: added")
    step("add no text", P("/v1/connectors", {"x": 1}))
    step("add text number", P("/v1/connectors", {"text": 5}))
    step("add bad yaml", P("/v1/connectors", {"text": "name: [unclosed"}))
    step("add taken", P("/v1/connectors", {"text": mine.replace("name: added", "name: testplatform")}))
    step("add", P("/v1/connectors", {"text": mine}))
    step("add again", P("/v1/connectors", {"text": mine}))
    step("add replace", P("/v1/connectors", {"text": mine, "replace": True}))
    step("add replace string", P("/v1/connectors", {"text": mine, "replace": "yes"}))
    step("connectors after add", G("/v1/connectors"))
    step("delete connector", D("/v1/connectors/added"))
    step("delete connector again", D("/v1/connectors/added"))
    step("delete builtin", D("/v1/connectors/testplatform"))
    step("delete bad name", D("/v1/connectors/a%2Fb"))
    step("delete long name", D("/v1/connectors/" + "a" * 65))

    # sessions: refusals, then two real ones
    for name, b in [
        ("session empty", {}),
        ("session connector number", {"connector": 5}),
        ("session hands string", {"connector": "acpc-test", "hands": "5"}),
        ("session hands float", {"connector": "acpc-test", "hands": 5.5}),
        ("session model number", {"connector": "acpc-test", "model": 1}),
        ("session no connector", {"connector": "nope"}),
        ("session hu on nm", {"connector": "testplatform", "model": "hu-blueprint"}),
        ("session nm solver", {"connector": "testplatform", "solver": "kestrel-river"}),
        ("session hu model", {"connector": "acpc-test", "model": "nm51"}),
        ("session hu search", {"connector": "acpc-test", "solver": "search"}),
        ("session hu texassolver", {"connector": "acpc-test", "solver": "texassolver"}),
    ]:
        step(name, P("/v1/sessions", b))
    step("session bad json", P("/v1/sessions", None, raw=b"["))
    p = platform("tools/acpc_platform.py", ACPC, "--seed 1", OUT / f"acpc-{side}.log")
    try:
        step("session hu start", P("/v1/sessions", {"connector": "acpc-test", "hands": 150}))
        tid = rec.get("session hu start", {}).get("body", {}).get("id")
        if tid:
            wait_table(tid)
            step("session hu", G(f"/v1/sessions/{tid}"))
    finally:
        p.kill()
        p.wait()
    p = platform("testplatform/ninemax_platform.py", NINE, "--seed 1", OUT / f"nine-{side}.log")
    try:
        step("session nm start", P("/v1/sessions", {"connector": "testplatform", "hands": 80, "tournaments": 2}))
        tid = rec.get("session nm start", {}).get("body", {}).get("id")
        if tid:
            wait_table(tid)
            step("session nm", G(f"/v1/sessions/{tid}"))
    finally:
        p.kill()
        p.wait()

    # practice
    for name, b in [
        ("practice bad json", None),
        ("practice seats string", {"seats": "nm51"}),
        ("practice seats number", {"seats": ["nm51", 3]}),
        ("practice one seat", {"seats": ["nm51"]}),
        ("practice ten seats", {"seats": ["nm51"] * 10}),
        ("practice two yous", {"seats": ["you", "You", "nm51"]}),
        ("practice only you", {"seats": ["you", "you"]}),
        ("practice no model", {"model": "nope"}),
        ("practice model number", {"model": 5}),
        ("practice hands string", {"model": "nm51", "hands": "5"}),
    ]:
        step(name, P("/v1/practice", b) if b is not None else P("/v1/practice", None, raw=b"{"))
    step("practice start", P("/v1/practice", {"model": "nm51", "hands": 40, "pace_ms": 0, "players": 6, "avg_bb": 15}))
    tid = rec.get("practice start", {}).get("body", {}).get("id")
    if tid:
        wait_table(tid)
        step("practice", G(f"/v1/sessions/{tid}"))
        step("act not your turn", P(f"/v1/practice/{tid}/act", {"slot": 0}))
    step(
        "match start",
        P("/v1/practice", {"seats": ["nm51", "nm30", "nm51", "nm30"], "hands": 60, "pace_ms": 0, "avg_bb": 12}),
    )
    tid = rec.get("match start", {}).get("body", {}).get("id")
    if tid:
        wait_table(tid)
        step("match", G(f"/v1/sessions/{tid}"))
        step("match.json", lambda: json.loads((RUN / "sessions" / f"{tid}-practice" / "match.json").read_text()))
    step(
        "human start",
        P(
            "/v1/practice",
            {
                "model": "nm51",
                "human": True,
                "hands": 12,
                "pace_ms": 0,
                "players": 4,
                "player": " Tester\u00e9 \u0007 ok ",
            },
        ),
    )
    tid = rec.get("human start", {}).get("body", {}).get("id")
    if tid:
        answered = 0
        t0 = time.time()
        while time.time() - t0 < 300:
            s = req("GET", f"/v1/sessions/{tid}")["body"]
            if s.get("status") != "playing":
                break
            st = s.get("state") or {}
            if st.get("type") == "practice_your_turn":
                if answered == 0:
                    step("act missing slot", P(f"/v1/practice/{tid}/act", {}))
                    step("act slot string", P(f"/v1/practice/{tid}/act", {"slot": "1"}))
                    step("act illegal", P(f"/v1/practice/{tid}/act", {"slot": 999}))
                    step("your turn", lambda st=st: st)
                ch = st["choices"]
                r = req("POST", f"/v1/practice/{tid}/act", {"slot": ch[len(ch) // 2]["slot"]})
                if r["status"] == 200:
                    answered += 1
                    # the next question: wait for the state to move on
                    for _ in range(500):
                        s2 = req("GET", f"/v1/sessions/{tid}")["body"]
                        if s2.get("state") != st or s2.get("status") != "playing":
                            break
                        time.sleep(0.01)
            else:
                time.sleep(0.02)
        wait_table(tid)
        step("human", G(f"/v1/sessions/{tid}"))
    step("act out of range", P("/v1/practice/99999999999/act", {"slot": 0}))
    step("act no table", P("/v1/practice/999/act", {"slot": 0}))
    step("session out of range", G("/v1/sessions/99999999999"))
    step("session none", G("/v1/sessions/999"))
    step("stop none", D("/v1/sessions/999"))
    step("sessions", G("/v1/sessions"))

    # the database and the opponents
    step("db", G("/v1/db"))
    step("db sessions", G("/v1/db/sessions?limit=3&offset=1"))
    step("db sessions bad", G("/v1/db/sessions?limit=abc&offset=-5"))
    step("hands", G("/v1/hands?limit=5"))
    step("hands session", G("/v1/hands?session=2&limit=3&offset=2"))
    step("hands connector", G("/v1/hands?connector=acpc-test&limit=2"))
    step("collusion", G("/v1/collusion"))
    step("collusion connector", G("/v1/collusion?connector=testplatform"))
    step("opponents", G("/v1/opponents"))
    step("opponents platform", G("/v1/opponents?platform=testplatform"))
    step("opponents player none", G("/v1/opponents?platform=testplatform&player=nobody"))
    ops = rec.get("opponents platform", {}).get("body", {}).get("players") or {}
    for who in sorted(ops)[:3]:
        step(f"opponent {who}", G(f"/v1/opponents?platform=testplatform&player={who}"))
        step(f"opponent {who} all", G(f"/v1/opponents?platform=testplatform&player={who}&all=1"))
    for sid in (1, 5, 40, 10**9):
        step(f"similar {sid}", G(f"/v1/spots/similar?spot={sid}&k=4"))
    step("similar no spot", G("/v1/spots/similar"))
    if args.spots:
        sp = dict(json.load(open(args.spots))[0], game="ninemax", model="nm51", similar=5)
        step("decide nm similar", P("/v1/decide", sp))

    # the events so far, from the start of the buffer
    seq = req("GET", "/v1/sessions")["body"].get("seq", 0)
    step("events", lambda: events_from(max(0, seq - 1500), seq))
    step("events tail", lambda: events_from(seq - 3, seq))
    step("events bad from", G("/v1/events?from=abc"))
    step("events from suffix", G("/v1/events?from=5x"))
    step("events bad id", G("/v1/events", headers={"Last-Event-ID": "7x"}))

    # the gateways (their events: a practice table started after subscribing)
    def rpc(i, m, p=None):
        return json.dumps({"jsonrpc": "2.0", "id": i, "method": m, **({"params": p} if p is not None else {})})

    step("ws origin", lambda: ws_session([(rpc(1, "health"), 1)], origin="http://evil.example"))
    step("ws own origin", lambda: ws_session([(rpc(1, "health"), 1)], origin=f"http://localhost:{PORT}"))
    step(
        "ws",
        lambda: ws_session(
            [
                (rpc(1, "health"), 1),
                (rpc("a", "list_engines"), 1),
                (rpc(2, "icm_equity", {"stacks": [3, 2, 1], "payouts": [0.7, 0.3]}), 1),
                (rpc(3, "icm_equity", {"stacks": "x", "payouts": [1]}), 1),
                (rpc(4, "icm_equity", {"stacks": [1] * 30, "payouts": [1]}), 1),
                (rpc(5, "session_status", {"id": 1}), 1),
                (rpc(6, "session_status", {"id": "1"}), 1),
                (rpc(7, "session_status"), 1),
                (rpc(8, "nope"), 1),
                (json.dumps({"jsonrpc": "2.0", "method": "health"}), 0),
                (json.dumps({"jsonrpc": "2.0", "method": "nope"}), 0),
                (rpc(9, "health", [1]), 1),
                (json.dumps({"jsonrpc": "2.0", "id": 10, "method": 3}), 1),
                (json.dumps([1, 2]), 1),
                ("{", 1),
                (rpc(11, "decide", {"game": "x"}), 1),
                (rpc(12, "start_session", {"connector": "nope"}), 1),
                (rpc(13, "stop_session", {"id": 999}), 1),
                (rpc(None, "health"), 1),
            ]
        ),
    )

    def subscribed():
        # the reply to start_practice and the table's events race each other: the reply apart, the events in order
        got = ws_session(
            [
                (rpc(1, "subscribe"), 1),
                (json.dumps({"jsonrpc": "2.0", "method": "subscribe"}), 0),
                (rpc(2, "start_practice", {"model": "nm51", "hands": 1, "pace_ms": 0, "players": 3}), 8),
            ]
        )
        replies = [x for x in got if "id" in x]
        for r in replies:
            if r.get("id") == 2 and "result" in r:
                wait_table(r["result"]["id"])
        return {"replies": replies, "events": [x for x in got if "id" not in x]}

    step("ws subscribe", subscribed)
    step(
        "tcp",
        lambda: tcp_session(
            [
                rpc(1, "health"),
                "",
                rpc(2, "icm_equity", {"stacks": [5, 5], "payouts": [1]}),
                "nope",
                "[1]",
                json.dumps({"jsonrpc": "2.0", "method": "health"}),
                rpc(3, "list_sessions"),
                rpc(4, "practice_act", {"id": 1}),
            ],
            6,
        ),
    )
    step("tcp first not object", lambda: tcp_session(["[1]", rpc(1, "health")], 1))
    step("tcp first bad", lambda: tcp_session(["nope", rpc(1, "health")], 1))

    def mcp():
        lines = [
            json.dumps(
                {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}
            ),
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "initialize"}),
            json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json.dumps({"jsonrpc": "2.0", "id": 3, "method": "ping"}),
            json.dumps({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}),
            json.dumps(
                {
                    "jsonrpc": "2.0",
                    "id": 5,
                    "method": "tools/call",
                    "params": {"name": "icm_equity", "arguments": {"stacks": [4, 3, 2], "payouts": [0.6, 0.4]}},
                }
            ),
            json.dumps({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "health"}}),
            json.dumps({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "nope"}}),
            json.dumps({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": 5}}),
            json.dumps(
                {"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "health", "arguments": 3}}
            ),
            json.dumps({"jsonrpc": "2.0", "id": 10, "method": "resources/list"}),
            json.dumps({"jsonrpc": "2.0", "id": 11, "method": "initialize", "params": {"protocolVersion": 3}}),
            "",
            "{",
            "[1]",
            json.dumps({"jsonrpc": "2.0", "id": None, "method": "ping"}),
            json.dumps({"jsonrpc": "2.0", "id": 12, "method": 5}),
            json.dumps({"jsonrpc": "2.0", "id": 13}),
        ]
        r = subprocess.run(
            bin_ + ["mcp", "--port", str(PORT)],
            input="\n".join(lines) + "\n",
            capture_output=True,
            text=True,
            timeout=120,
            env=ENV,
        )
        out = []
        for x in r.stdout.splitlines():
            j = json.loads(x)
            for c in (j.get("result") or {}).get("content", []):  # the tools' text is JSON too
                try:
                    c["text"] = json.loads(c["text"])
                except ValueError:
                    pass
            out.append(j)
        return {"rc": r.returncode, "replies": out}

    step("mcp", mcp)
    step(
        "already running",
        lambda: (lambda r: {"rc": r.returncode, "out": r.stdout.replace(side, "SIDE")})(
            subprocess.run(
                bin_ + ["serve", "--port", str(PORT), "--lan", "off"],
                capture_output=True,
                text=True,
                timeout=60,
                env=ENV,
            )
        ),
    )

    # ended tables: the newest 50 stay listed, older ones go when a table starts
    def prune():
        for _ in range(53):
            r = req("POST", "/v1/practice", {"model": "nm51", "hands": 1, "pace_ms": 0, "players": 2})
            wait_table(r["body"]["id"])
        return [(s["id"], s["status"]) for s in req("GET", "/v1/sessions")["body"]["sessions"]]

    step("prune", prune)

    # stopping a table, then the server
    step("stop start", P("/v1/practice", {"model": "nm51", "hands": 100000, "pace_ms": 50}))
    tid = rec.get("stop start", {}).get("body", {}).get("id")
    if tid:
        time.sleep(1)
        step("stop", D(f"/v1/sessions/{tid}"))
        wait_table(tid, 60)
        step(
            "stopped",
            lambda: {
                k: v
                for k, v in req("GET", f"/v1/sessions/{tid}")["body"].items()
                if k in ("status", "kind", "model", "id")
            },
        )
    step("shutdown", P("/v1/admin/shutdown", {}))
    return rec


ENV = {}


def run_side(side, bin_):
    global ENV
    if RUN.exists():
        shutil.rmtree(RUN)
    for d in ("home", "conn", "web/sub", "assets", "config", "sessions"):
        (RUN / d).mkdir(parents=True, exist_ok=True)
    (RUN / "web" / "index.html").write_text("<p>kestrel</p>\n")
    (RUN / "web" / "sub" / "index.html").write_text("<p>sub</p>\n")
    (RUN / "web" / "a b.txt").write_text("spaced\n")
    (RUN / "assets" / "site.css").write_text("p{}\n")
    (RUN / "assets" / "x.svg").write_text("<svg/>\n")
    os.chmod(RUN / "config", 0o700)
    tf = RUN / "config" / "token"
    tf.write_text(TOKEN + "\n")
    os.chmod(tf, 0o600)
    acpc = (K / "connectors" / "slumbot.yaml").read_text()
    acpc = acpc.replace("https://slumbot.com/api/", f"http://127.0.0.1:{ACPC}/api/").replace(
        "name: slumbot", "name: acpc-test"
    )
    acpc = "\n".join("  rate_limit_per_s: 0" if x.startswith("  rate_limit_per_s:") else x for x in acpc.splitlines())
    (RUN / "conn" / "acpc-test.yaml").write_text(acpc + "\n")
    tp = (K / "connectors" / "testplatform.yaml").read_text().replace("127.0.0.1:8793", f"127.0.0.1:{NINE}")
    (RUN / "conn" / "testplatform.yaml").write_text(tp)
    home = RUN / "home"
    ENV = dict(
        os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"), XDG_DATA_HOME=str(home / ".local/share")
    )
    ENV.pop("KESTREL_PUBLIC_HOSTS", None)
    cmd = bin_ + [
        "serve",
        "--port",
        str(PORT),
        "--ws-port",
        str(WS),
        "--tcp-port",
        str(TCP),
        "--pack",
        args.pack,
        "--models",
        args.models,
        "--connectors",
        str(RUN / "conn"),
        "--web",
        str(RUN / "web"),
        "--assets",
        str(RUN / "assets"),
        "--out",
        str(RUN / "sessions"),
        "--db",
        str(RUN / "k.db"),
        "--config",
        str(RUN / "config"),
        "--public-host",
        PUBLIC,
        "--salt",
        "77",
        "--default-model",
        "nm51",
    ]
    with socket.socket() as s:
        if s.connect_ex(("127.0.0.1", PORT)) == 0:
            raise SystemExit(f"port {PORT} is busy")
    t0 = time.time()
    srv = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=ENV)
    for _ in range(300):
        try:
            if req("GET", "/v1/health")["status"] == 200:
                break
        except OSError:
            time.sleep(0.1)
    try:
        rec = battery(bin_, side)
    finally:
        try:
            out, err = srv.communicate(timeout=120)
        except subprocess.TimeoutExpired:
            srv.kill()
            out, err = srv.communicate()
    rec["stdout"] = out.splitlines()
    rec["exit"] = srv.returncode
    print(f"{side}: {time.time() - t0:.1f}s, stderr: {err.strip()[-300:]!r}")
    dst = OUT / f"run-{side}"
    if dst.exists():
        shutil.rmtree(dst)
    shutil.move(str(RUN), dst)
    return rec


def mask(x, key=None):
    if key in TIME_KEYS:
        return "<time>"
    if isinstance(x, dict):
        return {k: mask(v, k) for k, v in x.items()}
    if isinstance(x, list):
        return [mask(v) for v in x]
    return x


def diff(a, b, path, out):
    if len(out) > 20:
        return
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            if k not in a or k not in b:
                out.append(f"{path}.{k}: only in {'rust' if k not in a else 'cpp'}")
            else:
                diff(a[k], b[k], f"{path}.{k}", out)
    elif isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            out.append(f"{path}: {len(a)} items vs {len(b)}")
        for k, (x, y) in enumerate(zip(a, b)):
            diff(x, y, f"{path}[{k}]", out)
    elif a != b or type(a) is not type(b):
        out.append(f"{path}: {json.dumps(a)[:200]} vs {json.dumps(b)[:200]}")


OUT.mkdir(parents=True, exist_ok=True)
cpp = run_side("cpp", args.cpp.split())
rust = run_side("rust", args.rust.split())
json.dump(cpp, open(OUT / "cpp.json", "w"), indent=1)
json.dump(rust, open(OUT / "rust.json", "w"), indent=1)
# differences in wording only, between the libraries that phrase the error
KNOWN = {
    "add bad yaml": "yaml-cpp's and yaml-rust2's syntax errors",
    "body chunk overflow": "the Rust caps chunked bodies too (413); httplib caps Content-Length only, then times out",
}
bad = 0
for name in list(cpp) + [n for n in rust if n not in cpp]:
    out = []
    diff(mask(cpp.get(name)), mask(rust.get(name)), "", out)
    if out and name in KNOWN:
        print(f"known {name}: {KNOWN[name]}: {out[0][:200]}")
    elif out:
        bad += 1
        print(f"DIFFER {name}:")
        for x in out:
            print("   ", x)
print(f"{len(cpp)} steps, {bad} differ")
sys.exit(1 if bad else 0)
