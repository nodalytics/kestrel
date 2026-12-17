"""Connector files and render templates for comparing the Rust port's connector loading with the C++:
python3 connector_cases.py SHIPPED_DIR OUT_DIR. Writes OUT_DIR/files/ (the shipped connectors, mutations of them that
each break one check, JSON forms, odd YAML scalars) and OUT_DIR/render.json (templates and variables)."""

import json
import os
import sys

SCALARS = [
    "123",
    "-0",
    "+5",
    "0x1A",
    "1e400",
    "1e-400",
    "1_000",
    ".5",
    "5.",
    "inf",
    "-inf",
    "nan",
    "NULL",
    "Null",
    "null",
    "~",
    "True",
    "true",
    "FALSE",
    "yes",
    "'123'",
    '"4.5"',
    "!!str 5",
    "! 5",
    "!!int 7",
    "99999999999999999999",
    "9223372036854775807",
    "-9223372036854775808",
    "1e5",
    "0b101",
    "0o17",
    "017",
    " 12",
    "12abc",
    "3.0",
    "1.10",
    "0.1",
    "1e+3",
    "INF",
    "0x1p3",
    "[1, 2.5, '3']",
    "{a: 1}",
    "",
    "~ ",
    "2026-12-18",
    "1:30",
]


def first_route(text):
    lines = text.splitlines()
    i = next(k for k, ln in enumerate(lines) if ln.startswith("routes:"))
    for ln in lines[i + 1 :]:
        if (
            ln.startswith("  ")
            and not ln.startswith("   ")
            and ln.strip().endswith(":")
            and not ln.strip().startswith("#")
        ):
            return ln.strip()[:-1]
    return "x"


def mutations(text):
    lines = text.splitlines()
    out = []

    def without(prefix):  # a top-level key and the indented block under it
        kept, skipping = [], False
        for ln in lines:
            if ln.startswith(prefix):
                skipping = True
                continue
            if skipping and (ln.startswith((" ", "\t")) or not ln.strip()):
                continue
            skipping = False
            kept.append(ln)
        return kept

    for key in ("name:", "codec:", "transport:", "routes:", "flow:", "fields:", "game:"):
        out.append(("drop-" + key[:-1], "\n".join(without(key))))

    def swap(prefix, new):
        return "\n".join(new if ln.startswith(prefix) else ln for ln in lines)

    def swap_block(prefix, new):
        kept = without(prefix)
        return "\n".join(kept + [new])

    out += [
        ("name-bad", swap("name:", "name: bad name!")),
        ("name-dots", swap("name:", "name: a..b")),
        ("name-long", swap("name:", "name: " + "x" * 65)),
        ("name-num", swap("name:", "name: 42")),
        ("name-quoted-num", swap("name:", 'name: "42"')),
        ("name-list", swap("name:", "name: [a, b]")),
        ("codec-empty", swap("codec:", "codec: ''")),
        ("game-plo", swap("game:", "game: {variant: plo, players: 2}")),
        ("game-float", swap("game:", "game: {players: 6.7, blinds: [25, 50.9], stack: 1e4}")),
        ("game-str", swap("game:", "game: {players: six}")),
        ("game-bool", swap("game:", "game: {players: true, stack: false}")),
        ("game-blinds-obj", swap("game:", "game: {blinds: {a: 1, b: 2}}")),
        ("game-blinds-3", swap("game:", "game: {blinds: [1, 2, 3]}")),
        ("game-blinds-str", swap("game:", "game: {blinds: [1, two]}")),
        ("game-null", swap("game:", "game:")),
        ("game-scalar", swap("game:", "game: 9")),
        ("flow-list", swap_block("flow:", "flow: [start, act]")),
        ("flow-noact", swap_block("flow:", "flow: {start: " + first_route(text) + "}")),
        ("flow-unknown", swap_block("flow:", "flow: {start: nowhere, act: nowhere}")),
        ("transport-scalar", swap_block("transport:", "transport: 5")),
        ("transport-ws-num", swap_block("transport:", "transport: {websocket: 7}")),
        ("routes-nopath", swap_block("routes:", "routes: {" + first_route(text) + ": {method: GET}}")),
        ("routes-badmethod", swap_block("routes:", "routes: {" + first_route(text) + ": {path: x, method: HEAD}}")),
        ("env-bad", text.replace("${token}", "${env:HOME}", 1) if "${token}" in text else text + "\nx: '${env:HOME}'"),
        ("env-unclosed", text + "\nx: '${env:KESTREL_OPEN'"),
        ("env-many", text + "\nx: ['${env:KESTREL_B}${env:KESTREL_A}', {y: '${env:KESTREL_B}'}]"),
        ("route-nopath", text + "\nroutes2: 1"),
        ("abs-path", text.replace("path: ", "path: https://other.example/x/", 1)),
        ("dup-key", text + "\nname: dup-of-" + (lines[0] if lines else "x").split()[-1].replace("#", "x")[:10]),
    ]
    return out


def main():
    shipped, out = sys.argv[1], sys.argv[2]
    files = os.path.join(out, "files")
    os.makedirs(files, exist_ok=True)
    n = 0

    def put(name, text):
        nonlocal n
        n += 1
        with open(os.path.join(files, f"{n:03d}-{name}"), "w") as f:
            f.write(text)

    for fn in sorted(os.listdir(shipped)):
        if not fn.endswith(".yaml"):
            continue
        text = open(os.path.join(shipped, fn)).read()
        base = fn[:-5]
        put(base + ".yaml", text)
        for tag, t in mutations(text):
            put(f"{base}-{tag}.yaml", t)
    for i, s in enumerate(SCALARS):
        put(f"scalar-{i}.yaml", f"name: s{i}\ncodec: acpc\nvalue: {s}\nlist: [{s}]\nmap: {{k: {s}}}\n")
    put("anchors.yaml", "name: an\ncodec: acpc\nbase: &b {x: 1, y: [a, b]}\nother: *b\nlist: [&v 5, *v]\n")
    put("block.yaml", "name: bl\ncodec: acpc\nlit: |\n  12\n  13\nfold: >-\n  true\n  false\nq: '7'\n")
    put("keys.yaml", "name: keys\ncodec: acpc\nmap: {1: a, true: b, ~: c, 2.5: d, 'q': e}\n")
    put("docs.yaml", "name: first\ncodec: acpc\n---\nname: second\ncodec: acpc\n")
    put("empty.yaml", "")
    put("comment-only.yaml", "# nothing\n")
    put("scalar-doc.yaml", "just text\n")
    put("list-doc.yaml", "- a\n- b\n")
    put("bad-syntax.yaml", "name: x\n  codec: [unclosed\n")
    put("tab.yaml", "name: x\n\tcodec: acpc\n")
    put("not-connector.txt", "name: skipped\n")
    put(
        "min.yml",
        "name: min\ncodec: acpc\ntransport: {base_url: 'http://127.0.0.1:1/'}\nroutes: {a: {path: x}}\nflow: {start: a, act: a}\nfields: {}\n",
    )
    put(
        "json-in-yaml.yaml",
        json.dumps(
            {
                "name": "jy",
                "codec": "acpc",
                "transport": {"websocket": "ws://h/"},
                "routes": {"a": {"message": {"t": "${x}"}, "method": "GET"}},
                "flow": {"start": "a", "act": "a"},
                "fields": {},
                "n": [1, 2.5, "3", None, True],
            }
        ),
    )
    put(
        "plain.json",
        json.dumps(
            {
                "name": "pj",
                "codec": "acpc",
                "transport": {"base_url": "https://a.example/v1"},
                "routes": {"a": {"path": "/abs"}, "b": {"path": "rel", "method": "PATCH"}},
                "flow": {"start": "a", "act": "b"},
                "fields": {"x": 1e-7, "big": 12345678901234567890},
            }
        ),
    )
    put("bad.json", "{not json")
    put(
        "method-bad.yaml",
        "name: mb\ncodec: acpc\ntransport: {base_url: 'http://h/'}\nroutes: {a: {path: x, method: HEAD}}\nflow: {start: a, act: a}\nfields: {}\n",
    )
    put(
        "method-num.yaml",
        "name: mn\ncodec: acpc\ntransport: {base_url: 'http://h/'}\nroutes: {a: {path: x, method: 5}}\nflow: {start: a, act: a}\nfields: {}\n",
    )
    put(
        "path-num.yaml",
        "name: pn\ncodec: acpc\ntransport: {base_url: 'http://h/'}\nroutes: {a: {path: 5}}\nflow: {start: a, act: a}\nfields: {}\n",
    )
    put(
        "ws-num.yaml",
        "name: wn\ncodec: acpc\ntransport: {base_url: 'http://h/', websocket: 3}\nroutes: {a: {path: x}}\nflow: {start: a, act: a}\nfields: {}\n",
    )
    put(
        "flow-scalar.yaml",
        "name: fs\ncodec: acpc\ntransport: {base_url: 'http://h/'}\nroutes: {a: {path: x}}\nflow: a\nfields: {}\n",
    )
    put(
        "routes-list.yaml",
        "name: rl\ncodec: acpc\ntransport: {base_url: 'http://h/'}\nroutes: [{path: x}]\nflow: {start: '0', act: '0'}\nfields: {}\n",
    )

    templates = [
        "${num:a}",
        "${num:b}",
        "${num:c}",
        "${num:d}",
        "${num:missing}",
        "${num:big}",
        "${num:sp}",
        "${num:a}x",
        "x${num:a}",
        "${a}${b}",
        "pre ${a} mid ${missing} post",
        "${",
        "a ${unclosed",
        "${}",
        "$${a}",
        "${env:KESTREL_T}",
        "${env:KESTREL_UNSET}",
        "${env:HOME}",
        "${env:}",
        "plain",
        "",
        {
            "k": "${missing}",
            "k2": "${a}",
            "k3": "x${missing}",
            "k4": "${env:KESTREL_UNSET}",
            "k5": "${num:missing}",
            "k6": "${a}${missing}",
            "k7": "${}",
            "n": 5,
            "l": ["${missing}", "${a}", {"z": "${missing}"}],
            "b": True,
        },
        ["${a}", 1, None, {"q": "${b}"}],
        12,
        1.5,
        None,
        True,
        {"token": "${token}", "incr": "${action}"},
    ]
    var_sets = [
        {"a": "12", "b": "1.5", "c": "abc", "d": "", "big": "1e400", "sp": " 7 ", "token": "t0", "action": "c"},
        {"a": "-3", "b": "[1]", "c": '{"x":1}', "d": "0", "big": "123456789012345678901", "sp": "7 x", "token": ""},
        {},
    ]
    with open(os.path.join(out, "render.json"), "w") as f:
        json.dump({"templates": templates, "vars": var_sets}, f)
    print(n, "files")


if __name__ == "__main__":
    main()
