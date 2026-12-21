#!/usr/bin/env bash
# A release package, laid out as the C++ install was (bin/ beside share/kestrel/), which kestreld finds beside itself:
#   package.sh VERSION NAME DATA OUT
# VERSION and NAME make the folder kestrel-VERSION-NAME; DATA holds models/ninemax/ and pack/ (the repository's root);
# the binaries come from target/release (or $KESTREL_BINS). Writes OUT/kestrel-VERSION-NAME.tar.gz (.zip on Windows).
set -euo pipefail
[ $# -eq 4 ] || { echo "usage: package.sh VERSION NAME DATA OUT" >&2; exit 2; }
version=$1 name=$2 data=$3 out=$4
k=$(cd "$(dirname "$0")/.." && pwd)
exe=""
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) exe=".exe" ;; esac

pkg="kestrel-$version-$name"
root="$out/$pkg"
share="$root/share/kestrel"
rm -rf "${root:?}"
mkdir -p "$root/bin" "$share/connectors" "$share/pack" "$share/licenses"

# kestreld, the desktop app, and the self-test that checks an install against research's vectors
for b in kestreld kestrel-app kestrel_selftest; do
    cp "${KESTREL_BINS:-$k/target/release}/$b$exe" "$root/bin/"
done
cp "$k/README.md" "$k/docs/design.md" "$share/"
cp "$k/scripts/install-desktop.sh" "$share/"
cp "$k/connectors/slumbot.yaml" "$share/connectors/"
cp -R "$k/kestrel/web" "$share/web"
cp -R "$k/assets" "$share/assets"
cp -R "$k/kestrel/tests/data" "$share/testdata"

# nm51 is the default; nm51-pro, nm51-pro2, nm46-pro, nm25-pro play a poker pro's preflop way; nm46 for aggressive
# tables; nm25 and nm17 earlier champions; nm30 bounty (PKO) tournaments; nm37 6-max cash (experimental)
for m in nm51 nm51-pro nm51-pro2 nm46-pro nm25-pro nm46 nm25 nm17 nm30 nm37; do
    src="$data/models/ninemax/$m"
    [ -f "$src/net.bin" ] || continue
    mkdir -p "$share/models/ninemax/$m"
    cp "$src/net.bin" "$src/net.json" "$share/models/ninemax/$m/"
done
# the 8-bit strategy, not training's avg.f32: four times the download for no measurable change (CMakeLists.txt)
for f in tree.tsv avg.u8 flop_buckets.u8 turn_buckets.u8 river_cuts.f32 meta.txt; do
    cp "$data/pack/$f" "$share/pack/"
done
# earlier packs, offered as hu-blueprint-NAME beside the default (packs/run2 when CI downloaded it)
for d in "$data"/packs/*/; do
    [ -f "$d/tree.tsv" ] || continue
    n=$(basename "$d")
    mkdir -p "$share/packs/$n"
    for f in tree.tsv avg.u8 flop_buckets.u8 turn_buckets.u8 river_cuts.f32 meta.txt; do
        cp "$d/$f" "$share/packs/$n/"
    done
done

# the licences of the crates compiled into the binaries
py=$(command -v python3 || command -v python)  # Windows' runners name it python
(cd "$k" && cargo metadata --format-version 1 --locked) | "$py" -c '
import json, sys
m = json.load(sys.stdin)
used = {n["id"] for n in m["resolve"]["nodes"]}
rows = sorted({(p["name"], p["version"], p.get("license") or "see its repository", p.get("repository") or "")
               for p in m["packages"] if p["id"] in used and p["source"]})
print("Kestrel is built with these crates (name, version, licence, source):\n")
for r in rows:
    print("  ".join(r))
' > "$share/licenses/crates.txt"

cd "$out"
if [ -n "$exe" ]; then
    7z a -bd -tzip "$pkg.zip" "$pkg" > /dev/null
else
    tar -czf "$pkg.tar.gz" "$pkg"
fi
ls -la "$out"
