#!/bin/bash
# One-command setup + launch for the VLM sidecar (reader + grounder).
#
#   scripts/vlm-setup.sh [--port N] [--device N] [--venv DIR] [--model ID]
#                        [--revision HASH] [--smoke-frame PNG]
#
# Idempotent: reuses an existing venv, a cached model, and a sidecar already ready on the port.
set -euo pipefail

PORT=8807
DEVICE=2
MODEL="Qwen/Qwen3-VL-8B-Instruct"
REVISION=""
SMOKE=""
HERE="$(cd "$(dirname "$0")" && pwd)"
VLM_DIR="$(cd "$HERE/../connectors/acr-desktop/vlm" && pwd)"
VENV="${VLM_VENV:-$HOME/.cache/kestrel-vlm/venv}"

while [ $# -gt 0 ]; do
  case "$1" in
    --port) PORT="$2"; shift 2;;
    --device) DEVICE="$2"; shift 2;;
    --venv) VENV="$2"; shift 2;;
    --model) MODEL="$2"; shift 2;;
    --revision) REVISION="$2"; shift 2;;
    --smoke-frame) SMOKE="$2"; shift 2;;
    *) echo "unknown arg: $1" >&2; exit 2;;
  esac
done
PY="$VENV/bin/python"

health_ready() { curl -s "http://127.0.0.1:$PORT/health" 2>/dev/null | grep -q '"ready": true'; }

# 1. venv + deps (idempotent)
if [ ! -x "$PY" ]; then
  echo "creating venv at $VENV"
  python3 -m venv "$VENV"
fi
if ! "$PY" -c "import torch, transformers, qwen_vl_utils, accelerate, PIL" >/dev/null 2>&1; then
  echo "installing deps into $VENV"
  "$PY" -m pip install -q --upgrade pip
  # Pinned to the versions validated on the lab (reproducibility + supply-chain: an unpinned
  # transformers/qwen-vl-utils can change the model-loading code path, and trust_remote_code runs
  # model-repo code — pair this with serve.py --revision to freeze the weights/code too). torch is
  # pinned without the local +cuXXX tag so pip selects the right CUDA build for the host.
  "$PY" -m pip install -q \
    "torch==2.11.0" "transformers==5.27.1" "qwen-vl-utils==0.0.14" "accelerate==1.16.0" "pillow==13.0.0"
fi

# 2. model weights (idempotent: download only if not already cached)
if ! "$PY" -c "from huggingface_hub import snapshot_download as s; s('$MODEL', local_files_only=True)" \
      >/dev/null 2>&1; then
  echo "downloading model $MODEL (one-time)"
  "$PY" -c "from huggingface_hub import snapshot_download as s; s('$MODEL')"
fi

# 3. launch (idempotent: reuse a sidecar already ready on this port, but only if it is OUR model)
if health_ready; then
  CUR=$(curl -s "http://127.0.0.1:$PORT/health" \
        | "$PY" -c "import sys,json;print(json.load(sys.stdin).get('model') or '')" 2>/dev/null || true)
  if [ "$CUR" = "$MODEL" ]; then
    echo "sidecar already ready on $PORT (model $CUR)"
  else
    echo "FAIL: a different model ('$CUR') is already serving on $PORT; refusing to reuse." >&2
    echo "      stop it or choose another --port." >&2
    exit 1
  fi
else
  LOG="$VENV/serve_$PORT.log"
  echo "launching serve.py on 127.0.0.1:$PORT (device $DEVICE); log: $LOG"
  REV_ARG=()
  [ -n "$REVISION" ] && REV_ARG=(--revision "$REVISION")
  CUDA_DEVICE_ORDER=PCI_BUS_ID CUDA_VISIBLE_DEVICES="$DEVICE" \
    setsid "$PY" "$VLM_DIR/serve.py" --port "$PORT" --host 127.0.0.1 --model "$MODEL" \
    "${REV_ARG[@]}" >"$LOG" 2>&1 </dev/null &
  for _ in $(seq 1 300); do
    health_ready && break
    sleep 1
  done
  if ! health_ready; then
    echo "FAIL: sidecar not ready; last log lines:" >&2
    tail -20 "$LOG" >&2 || true
    exit 1
  fi
fi
echo "health ready on 127.0.0.1:$PORT"

# 4. optional smoke read
if [ -n "$SMOKE" ]; then
  echo "smoke /read on $SMOKE"
  curl -s -X POST "http://127.0.0.1:$PORT/read" -H 'Content-Type: application/json' \
    -d "{\"frame\": \"$SMOKE\", \"calibration\": \"catlin6max\"}" \
    | "$PY" -c "import sys,json; d=json.load(sys.stdin)['doc']; \
assert {'players','board','hole','numbers','button'} <= set(d); print('smoke read OK')"
fi
echo "vlm-setup done (port $PORT)"
