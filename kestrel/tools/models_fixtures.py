"""Fixtures for comparing the Rust port's model handling with the C++ (kestrel_models_dump, models_check):
files whose sizes sit on SHA-256's block edges, model folders that verify and ones that do not, and packages to
install, good and bad. Writes DIR/plan.json, which both tools read.
    python3 models_fixtures.py DIR
"""

import hashlib
import json
import os
import random
import sys
import tarfile


def sha(p):
    return hashlib.sha256(open(p, "rb").read()).hexdigest()


def model(d, name, files, mutate=None):
    os.makedirs(d, exist_ok=True)
    hashes = {}
    for f, size in files.items():
        p = os.path.join(d, f)
        open(p, "wb").write(random.randbytes(size))
        hashes[f] = sha(p)
    meta = {"name": name, "version": "1.0", "game": "ninemax", "about": "a test model", "players": 9, "files": hashes}
    if mutate:
        mutate(d, meta)
    if meta is not None:
        text = meta if isinstance(meta, str) else json.dumps(meta)
        open(os.path.join(d, "model.json"), "w").write(text)


def package(path, folder, arcname, sidecar=True, wrong=False):
    with tarfile.open(path, "w:gz") as t:
        if folder:
            t.add(folder, arcname=arcname)
    if sidecar:
        h = "0" * 64 if wrong else sha(path)
        open(path + ".sha256", "w").write(f"{h}  {os.path.basename(path)}\n")


def main(root):
    random.seed(7)
    root = os.path.abspath(root)
    files = os.path.join(root, "files")
    os.makedirs(files, exist_ok=True)
    shas = []
    for n in [0, 1, 55, 56, 57, 63, 64, 65, 119, 120, 1000, (1 << 20) - 1, 1 << 20, (1 << 20) + 1, 3 * (1 << 20) + 17]:
        p = os.path.join(files, f"f{n}.bin")
        open(p, "wb").write(random.randbytes(n))
        shas.append(p)
    shas.append(os.path.join(files, "missing.bin"))

    lib = os.path.join(root, "library")
    two = {"net.bin": 5000, "net.json": 300}
    model(os.path.join(lib, "good"), "nm-good", two)
    model(os.path.join(lib, "good2"), "nm-good", two)  # the same name twice
    model(os.path.join(lib, "alpha"), "alpha", {"net.bin": 70})
    model(os.path.join(lib, "tampered"), "tampered", two, lambda d, m: open(os.path.join(d, "net.bin"), "ab").write(b"x"))
    model(os.path.join(lib, "missing"), "missing", two, lambda d, m: os.remove(os.path.join(d, "net.json")))
    model(os.path.join(lib, "nofiles"), "nofiles", {}, None)
    model(os.path.join(lib, "dotdot"), "dotdot", two, lambda d, m: m["files"].update({"../x": "00"}))
    os.makedirs(os.path.join(lib, "notjson"), exist_ok=True)
    open(os.path.join(lib, "notjson", "model.json"), "w").write("{not json")
    os.makedirs(os.path.join(lib, "nomodel"), exist_ok=True)  # no model.json: not listed

    pk = os.path.join(root, "packages")
    os.makedirs(pk, exist_ok=True)
    src = os.path.join(root, "src")
    model(os.path.join(src, "okmodel"), "okmodel", two)
    model(os.path.join(src, "badname"), "-bad name", two)
    model(os.path.join(src, "escape"), "..", two)
    model(os.path.join(src, "broken"), "broken", two, lambda d, m: m["files"].update({"net.bin": "0" * 64}))
    plans = []
    for name, folder, kw in [
        ("ok", "okmodel", {}),
        ("again", "okmodel", {}),  # installed over itself
        ("nosidecar", "okmodel", {"sidecar": False}),
        ("wrongsum", "okmodel", {"wrong": True}),
        ("badname", "badname", {}),
        ("escape", "escape", {}),
        ("broken", "broken", {}),
        ("empty", None, {}),
    ]:
        p = os.path.join(pk, f"{name}.tar.gz")
        package(p, os.path.join(src, folder) if folder else None, folder or "", **kw)
        plans.append(p)
    plans.append(os.path.join(pk, "absent.tar.gz"))
    plan = {"sha": shas, "list": [lib, os.path.join(root, "nowhere")], "install": plans}
    json.dump(plan, open(os.path.join(root, "plan.json"), "w"), indent=1)


if __name__ == "__main__":
    main(sys.argv[1])
