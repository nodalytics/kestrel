#!/usr/bin/env bash
# Probe a local kestreld for the server hardening checks: malformed input is a 400 (not a 500), and the shutdown route
# refuses a request that came through a public host name, even from this computer (a reverse proxy on the same machine).
# A refused session leaves no table. Adding and removing connectors: this computer only, checked, never a shipped name, and seen at once.
# Starts its own server on a free port with a scratch config, sessions folder and no database, and stops it by its PID.
#   tests/server_check.sh path/to/kestreld          (exits 1 on a failure)
set -u
KD=${1:?usage: server_check.sh KESTRELD}
T=$(mktemp -d)
PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
SHIPPED=$(cd "$(dirname "$0")/../connectors" && pwd)  # the repo's connector files (slumbot: a heads-up one)
XDG_CONFIG_HOME="$T/xdg" "$KD" serve --port "$PORT" --lan on --public-host kestrel.test --config "$T/cfg" --out "$T/out" --db off \
    --ws-port 0 --tcp-port 0 --pack "$T/nopack" --connectors "$SHIPPED" > "$T/server.log" 2>&1 &
PID=$!
cleanup() {
    kill "$PID" 2> /dev/null && wait "$PID" 2> /dev/null
    rm -rf "$T"
}
trap cleanup EXIT
B="http://127.0.0.1:$PORT"
for _ in $(seq 1 100); do
    curl -s -o /dev/null "$B/v1/health" && break
    sleep 0.1
done
TOKEN=$(cat "$T/cfg/token" 2> /dev/null)
fails=0
expect() {  # expect WANT DESCRIPTION curl-args...
    local want=$1 what=$2
    shift 2
    local got
    got=$(curl -s -o "$T/body" -w '%{http_code}' --max-time 3 "$@")
    if [ "$got" = "$want" ]; then
        printf '  ok   %s: %s\n' "$got" "$what"
    else
        printf '  FAIL %s (want %s): %s  %s\n' "$got" "$want" "$what" "$(head -c 160 "$T/body")"
        fails=$((fails + 1))
    fi
}
J=(-H 'Content-Type: application/json')
within() {  # within SECONDS CMD...: GNU timeout where there is one; macOS has none, but has perl
    if command -v timeout > /dev/null 2>&1; then timeout "$@"; else perl -e 'alarm shift; exec @ARGV' "$@"; fi
}
echo "kestreld on port $PORT (--lan on --public-host kestrel.test):"
# the access token's file: readable by its owner only (Windows: a protected list, the owner and SYSTEM)
if command -v icacls > /dev/null 2>&1; then
    acl=$(icacls "$(cygpath -w "$T/cfg/token")" 2> /dev/null)
    if echo "$acl" | grep -q 'OWNER RIGHTS:(F)' && ! echo "$acl" | grep -qE '(Users|Everyone|Administrators|\(I\))'; then
        echo "  ok   the token file is its owner's only"
    else
        echo "  FAIL the token file's access list: $acl"
        fails=$((fails + 1))
    fi
else
    mode=$(stat -c %a "$T/cfg/token" 2> /dev/null || stat -f %Lp "$T/cfg/token")
    if [ "$mode" = 600 ]; then echo "  ok   the token file is its owner's only (600)"; else
        echo "  FAIL the token file's mode is $mode, not 600"
        fails=$((fails + 1))
    fi
fi
expect 200 "GET /v1/health" "$B/v1/health"
expect 400 "GET /v1/sessions/<20 digits> (int overflow)" "$B/v1/sessions/99999999999999999999"
expect 400 "DELETE /v1/sessions/<20 digits>" -X DELETE "$B/v1/sessions/99999999999999999999"
expect 400 "POST /v1/practice/<20 digits>/act" "${J[@]}" -d '{"slot":1}' "$B/v1/practice/99999999999999999999/act"
expect 400 "GET /v1/events, Last-Event-ID: abc" -H 'Last-Event-ID: abc' "$B/v1/events"
expect 400 "GET /v1/events?from=abc" "$B/v1/events?from=abc"
expect 400 'POST /v1/sessions {"connector":5}' "${J[@]}" -d '{"connector":5}' "$B/v1/sessions"
expect 400 'POST /v1/sessions {"connector":"x","hands":"lots"}' "${J[@]}" -d '{"connector":"x","hands":"lots"}' "$B/v1/sessions"
expect 400 'POST /v1/sessions {"connector":"x","model":7}' "${J[@]}" -d '{"connector":"x","model":7}' "$B/v1/sessions"
expect 400 'POST /v1/practice {"model":[]}' "${J[@]}" -d '{"model":[]}' "$B/v1/practice"
expect 400 'POST /v1/decide {"game":5}' "${J[@]}" -d '{"game":5}' "$B/v1/decide"
head -c $((17 << 20)) /dev/zero > "$T/big"  # past the 16 MB cap: refused, not held in memory
expect 413 "POST /v1/decide, a 17 MB body" "${J[@]}" --data-binary @"$T/big" "$B/v1/decide"
# MCP: a method that is not a string is an invalid request, answered; it used to throw and end kestreld mcp
mcp=$(printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":5}' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' |
    within 10 "$KD" mcp --port "$PORT" 2> /dev/null)
if echo "$mcp" | grep -q '"code":-32600' && echo "$mcp" | grep -q '"id":2'; then
    echo "  ok   mcp: a non-string method is an invalid request, and the next request is answered"
else
    echo "  FAIL mcp: $(echo "$mcp" | head -c 200)"
    fails=$((fails + 1))
fi
# a session refused after its checks (here: no data pack) must leave no table behind
expect 400 'POST /v1/sessions {"connector":"slumbot"}, no data pack' "${J[@]}" -d '{"connector":"slumbot"}' "$B/v1/sessions"
if grep -q 'data pack' "$T/body" && curl -s "$B/v1/sessions" | grep -q '"sessions":\[\]'; then
    echo "  ok   the refused session left no table"
else
    echo "  FAIL a refused session left a table, or was refused before the pack check: $(curl -s "$B/v1/sessions" | head -c 160)"
    fails=$((fails + 1))
fi
expect 403 "public host, wrong token" -H 'Host: kestrel.test' -H 'X-Kestrel-Token: 0000' "$B/v1/health"
expect 200 "public host, the token" -H 'Host: kestrel.test' -H "X-Kestrel-Token: $TOKEN" "$B/v1/health"
expect 403 "POST /v1/admin/shutdown through the public host (a proxy on this computer)" "${J[@]}" \
    -H 'Host: kestrel.test' -H "X-Kestrel-Token: $TOKEN" -X POST -d '{}' "$B/v1/admin/shutdown"
C='name: probe-conn\ncodec: structured\ntransport: {base_url: \"http://127.0.0.1:9/\"}\nroutes: {s: {path: /a}}\nflow: {start: s, act: s}\nfields: {}\n'
expect 400 'POST /v1/connectors {"text":5}' "${J[@]}" -d '{"text":5}' "$B/v1/connectors"
expect 400 "POST /v1/connectors, no routes" "${J[@]}" -d '{"text":"name: x\ncodec: structured\n"}' "$B/v1/connectors"
expect 403 "POST /v1/connectors through the public host, with the token" "${J[@]}" -H 'Host: kestrel.test' \
    -H "X-Kestrel-Token: $TOKEN" -d "{\"text\":\"$C\"}" "$B/v1/connectors"
expect 403 "POST /v1/connectors from another site" "${J[@]}" -H "Origin: http://evil.test" -d "{\"text\":\"$C\"}" "$B/v1/connectors"
expect 200 "POST /v1/connectors (add)" "${J[@]}" -d "{\"text\":\"$C\"}" "$B/v1/connectors"
expect 400 "POST /v1/connectors, the same name again" "${J[@]}" -d "{\"text\":\"$C\"}" "$B/v1/connectors"
expect 200 "POST /v1/connectors, replace" "${J[@]}" -d "{\"text\":\"$C\",\"replace\":true}" "$B/v1/connectors"
printf 'name: dropped-conn\ncodec: structured\ntransport: {base_url: "http://127.0.0.1:9/"}\nroutes: {s: {path: /a}}\nflow: {start: s, act: s}\nfields: {}\n' \
    > "$T/xdg/kestrel/connectors/dropped.yaml"
expect 200 "POST /v1/connectors/reload" "${J[@]}" -d '{}' "$B/v1/connectors/reload"
if grep -q '"dropped-conn"' "$T/body" && grep -q '"probe-conn"' "$T/body"; then
    echo "  ok   a file copied into the folder is listed without a restart"
else
    echo "  FAIL the added or copied connector is not listed"
    fails=$((fails + 1))
fi
expect 200 "DELETE /v1/connectors/probe-conn" -X DELETE "$B/v1/connectors/probe-conn"
expect 404 "DELETE /v1/connectors/probe-conn again" -X DELETE "$B/v1/connectors/probe-conn"
sleep 0.5  # the shutdown route stops the server 200 ms after replying
expect 200 "still serving after that" "$B/v1/health"
expect 200 "POST /v1/admin/shutdown from this computer" "${J[@]}" -X POST -d '{}' "$B/v1/admin/shutdown"
for _ in $(seq 1 50); do
    kill -0 "$PID" 2> /dev/null || break
    sleep 0.1
done
if kill -0 "$PID" 2> /dev/null; then
    echo "  FAIL the server did not stop after the local shutdown"
    fails=$((fails + 1))
else
    echo "  ok   stopped"
fi
[ "$fails" = 0 ] && echo PASS || echo "FAIL ($fails)"
[ "$fails" = 0 ]
