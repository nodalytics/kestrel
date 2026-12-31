#!/bin/bash
# Task 2 test (LAB ONLY): prove vlm-setup.sh brings up a ready, reading sidecar.
# Reuses the lab's existing venv + cached model (no 16 GB re-download). Skips off-lab.
set -u
VENV="$HOME/vlm-bakeoff/venv"
FIX="$HOME/kestrel-vlm-loop/.secrets/caps/tablecrop.png"
HERE="$(cd "$(dirname "$0")" && pwd)"
PORT=8814

if [ ! -x "$VENV/bin/python" ] || [ ! -f "$FIX" ]; then
  echo "SKIP: needs lab venv ($VENV) + fixture ($FIX)"
  exit 0
fi

cleanup() { pkill -f "[s]erve.py --port $PORT" 2>/dev/null || true; }
trap cleanup EXIT
cleanup  # clear any stale sidecar on our test port

set -e
# Bring up the sidecar reusing the existing venv + cached model, with a smoke read.
"$HERE/vlm-setup.sh" --port "$PORT" --device 2 --venv "$VENV" --smoke-frame "$FIX"

# Assert /health ready.
H=$(curl -s "http://127.0.0.1:$PORT/health")
echo "health: $H"
echo "$H" | grep -q '"ready": true' || { echo "FAIL: /health not ready"; exit 1; }

# Assert /read returns a doc with the required keys.
curl -s -X POST "http://127.0.0.1:$PORT/read" -H 'Content-Type: application/json' \
  -d "{\"frame\": \"$FIX\", \"calibration\": \"catlin6max\"}" \
  | "$VENV/bin/python" -c "import sys,json; d=json.load(sys.stdin)['doc']; \
assert {'players','board','hole','numbers','button'} <= set(d), d.keys(); \
assert {'pot','sb','bb','ante'} <= set(d['numbers']); \
print('read OK:', len(d['players']), 'players')"

echo "PASS"
