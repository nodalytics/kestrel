"""Compare kestrel_connector_dump with the Rust connector_check: python3 compare_connector_files.py CPP.json
RUST.json CPP_DIR RUST_DIR. Exact, except the wording of a syntax error: yaml-cpp and yaml-rust2 (or nlohmann and
serde_json) reject the same files in their own words, so those compare as "a YAML (JSON) syntax error". Exit status
1 on any difference."""

import json
import re
import sys

# a message starts the string, or follows "<path>: " in a folder's errors (a path may end in ".yaml: ")
YAML = re.compile(r"(?:^|(?<=: ))(?:yaml-cpp: error at line \d+, column \d+: |yaml: (?!.*\.yaml: )).*")
JSON = re.compile(r"(?:^|(?<=: ))(?:\[json\.exception\.parse_error\.\d+\] |json: ).*")


def norm(v):
    if isinstance(v, dict):
        return {k: norm(x) for k, x in v.items()}
    if isinstance(v, list):
        return [norm(x) for x in v]
    if isinstance(v, str):
        return JSON.sub("<a JSON syntax error>", YAML.sub("<a YAML syntax error>", v))
    return v


def main():
    a_file, b_file, a_dir, b_dir = sys.argv[1:5]
    with open(a_file) as fa, open(b_file) as fb:
        a = norm(json.loads(fa.read().replace(a_dir, "<dir>")))
        b = norm(json.loads(fb.read().replace(b_dir, "<dir>")))
    bad = []
    for k in sorted(set(a) | set(b)):
        if a.get(k) == b.get(k):
            continue
        if isinstance(a.get(k), dict) and isinstance(b.get(k), dict):
            bad += [f"{k}.{n}" for n in sorted(set(a[k]) | set(b[k])) if a[k].get(n) != b[k].get(n)]
        else:
            bad.append(k)
    syntax = sum(1 for v in a["load"].values() if v.get("error", "").endswith("syntax error>"))
    print(
        f"{len(a['load'])} files ({syntax} syntax errors), {len(a['render'])} renders, {len(a['install'])} install "
        f"steps; differ: {bad or 'none'}"
    )
    for k in bad[:10]:
        print(" ", k)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
