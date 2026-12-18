#!/bin/bash
# Sessions end to end, the C++ (kestreld play) against the Rust (kestreld play): each case plays a freshly started, seeded
# test platform once with each, and compare_sessions.py compares what they wrote. Exit status: the cases that differ.
#   compare_sessions.sh KESTRELD RUST_KESTRELD PYTHON OUT MODELS PACK [CASE...]
# PYTHON needs pokerkit and websockets 14.1. Ports 8793, 8794, 8796, 8798 and 8799 must be free.
set -u
KESTRELD=$1 PLAY=$2 PY=$3 OUT=$4 M=$5 P=$6
shift 6
K=$(cd "$(dirname "$0")/.." && pwd)
T=$K/testplatform
mkdir -p "$OUT"
sed -e "s#https://slumbot.com/api/#http://127.0.0.1:8796/api/#" -e "s#^  rate_limit_per_s: .*#  rate_limit_per_s: 0#" \
  "$K/connectors/slumbot.yaml" > "$OUT/acpc-test.yaml"
export KESTREL_TESTWS_KEY=test

# one session: SIDE NAME PORT CONNECTOR PLATFORM_ARGS -- PLAY_ARGS
one() {
  local side=$1 dir=$2 port=$3 conn=$4 pargs=$5
  shift 5
  rm -rf "${dir:?}"
  mkdir -p "$dir"
  if ss -ltn | grep -q ":$port "; then echo "port $port busy"; return 3; fi
  # the platform seeded throughout: its own --seed, and the random module for anything drawn outside it
  "$PY" -c "import random, runpy, sys; random.seed(1); sys.path.insert(0, sys.argv[1]); \
sys.argv = [sys.argv[2], '--port', sys.argv[3]] + sys.argv[4].split(); runpy.run_path(sys.argv[0], run_name='__main__')" \
    "$T" "$K/$PLATFORM" "$port" "$pargs" > "$dir/platform.log" 2>&1 &
  local pid=$!
  for _ in $(seq 1 100); do ss -ltn | grep -q ":$port " && break; sleep 0.1; done
  if ! ss -ltn | grep -q ":$port "; then
    echo "platform did not start: $(tail -1 "$dir/platform.log")"
    kill $pid 2>/dev/null
    return 4
  fi
  local bin=$KESTREL_BIN
  [ "$side" = rust ] && bin="$PLAY play"
  timeout "${SESSION_LIMIT:-300}" /usr/bin/time -f "$side %es" $bin "$conn" --out "$dir" --db "$dir/k.db" "$@" \
    > "$dir/stdout.log" 2> "$dir/stderr.log"
  local rc=$?
  tail -1 "$dir/stderr.log"
  kill $pid 2>/dev/null
  wait $pid 2>/dev/null
  return $rc
}

fails=0
# CASE NAME PLATFORM PORT CONNECTOR PLATFORM_ARGS PLAY_ARGS...
case_() {
  local name=$1 port=$3 conn=$4 pargs=$5
  PLATFORM=$2
  shift 5
  if [ ${#WANT[@]} -gt 0 ] && [[ ! " ${WANT[*]} " =~ " $name " ]]; then return; fi
  echo "== $name"
  KESTREL_BIN="$KESTRELD play"
  one cpp "$OUT/$name-cpp" "$port" "$conn" "$pargs" "$@" || { fails=$((fails + 1)); return; }
  one rust "$OUT/$name-rust" "$port" "$conn" "$pargs" "$@" || { fails=$((fails + 1)); return; }
  python3 "$K/tools/compare_sessions.py" "$OUT/$name-cpp" "$OUT/$name-rust" || fails=$((fails + 1))
}
WANT=("$@")
C=$K/connectors
HU="--pack $P"
NM="--pack $P --model $M"
REF=tools/refusing_platform.py
case_ ninemax testplatform/ninemax_platform.py 8793 $C/testplatform.yaml "--seed 1" --hands 300 --tournaments 4 --seed 3 $NM/nm51
case_ ninemax-nm30 testplatform/ninemax_platform.py 8793 $C/testplatform.yaml "--seed 1" --hands 150 --tournaments 2 --seed 5 $NM/nm30
case_ mtt testplatform/mtt_platform.py 8794 $C/testplatform-mtt.yaml "--seed 1" --hands 150 --tournaments 2 --seed 11 $NM/nm51
case_ ws testplatform/ws_platform.py 8798 $C/testplatform-ws.yaml "--key test --seed 1" --hands 100 --tournaments 2 --seed 13 $NM/nm51
case_ mtt-ws testplatform/mtt_ws_platform.py 8799 $C/testplatform-mtt-ws.yaml "--key test --seed 1" --hands 120 --tournaments 2 --seed 15 $NM/nm51
case_ headsup tools/acpc_platform.py 8796 "$OUT/acpc-test.yaml" "--seed 1" --hands 1000 --seed 2 --salt 123456789 $HU
case_ headsup-river tools/acpc_platform.py 8796 "$OUT/acpc-test.yaml" "--seed 1" --hands 60 --seed 9 --salt 5 --solver kestrel-river $HU
case_ headsup-refused tools/acpc_platform.py 8796 "$OUT/acpc-test.yaml" "--seed 1 --refuse 0.5 --refuse-calls 0.3" --hands 300 --seed 4 --salt 9 $HU
case_ headsup-stops tools/acpc_platform.py 8796 "$OUT/acpc-test.yaml" "--seed 1 --refuse 0.9 --refuse-calls 0.9" --hands 300 --seed 4 --salt 9 --max-errors 4 $HU
case_ ninemax-refused $REF 8793 $C/testplatform.yaml "--platform $T/ninemax_platform.py --seed 1 --refuse 0.4" --hands 150 --tournaments 3 --seed 3 $NM/nm51
case_ mtt-refused $REF 8794 $C/testplatform-mtt.yaml "--platform $T/mtt_platform.py --seed 1 --refuse 0.4" --hands 120 --tournaments 2 --seed 3 $NM/nm51
case_ ws-refused $REF 8798 $C/testplatform-ws.yaml "--platform $T/ws_platform.py --key test --seed 1 --refuse 0.4" --hands 100 --tournaments 2 --seed 3 $NM/nm51
case_ mtt-ws-refused $REF 8799 $C/testplatform-mtt-ws.yaml "--platform $T/mtt_ws_platform.py --key test --seed 1 --refuse 0.4" --hands 100 --tournaments 2 --seed 3 $NM/nm51
echo "sessions differing or failed: $fails"
exit $fails
