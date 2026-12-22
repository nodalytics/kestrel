"""The multi-table test platform over a WebSocket (connectors/testplatform-mtt-ws.yaml), 2026-12-05: no polling.

The same tournaments as mtt_platform.py (its tables, bots, ladder and field), pushed instead of polled. After the
client joins or moves, the bots play on until it is the client's turn again or its tournament is over, and the server
sends one message:

  your_turn  {turn_token, ...the table state}: the document mtt_platform.py's GET /state returns (you, hand, payouts,
             players_left, field, tables, last_hand, chips), with a token the move must carry
  finished   {finished, place, prize, chips, hands, entrants}: the client's tournament is over; join again to play on

  client: join {name}, action {action: fold|check|call|raise|allin, amount (raise: the street total), turn_token}
  server also: action_ack, action_rejected {code} (the move is not played; the turn stands), error {code}

The key is checked as `Authorization: Bearer <key>`, else error auth_failed and close 4001. Binds 127.0.0.1 only.

Usage: uv run --with websockets==14.1 --project research python kestrel/testplatform/mtt_ws_platform.py \\
           [--port 8799] [--key test] [--tables 5] [--paid 9] [--seed 1] [--field off] [--bots net,...]
"""

import argparse
import asyncio
import hmac
import json
import random
import secrets
import sys
from pathlib import Path

from websockets.asyncio.server import serve

sys.path.insert(0, str(Path(__file__).resolve().parent))
from mtt_platform import MTT  # noqa: E402
from ninemax_platform import BOTS  # noqa: E402


class Session:
    def __init__(self, ws, a, rng, memory, table_id):
        self.ws, self.a, self.rng, self.memory, self.table_id = ws, a, rng, memory, table_id
        self.t, self.token = None, None

    async def send(self, m):
        await self.ws.send(json.dumps(m))

    async def push(self):
        """The client's next turn, or the end of its tournament."""
        v = self.t.view()
        if v.get("finished"):
            self.t, self.token = None, None
            return await self.send({"type": "finished", **v})
        self.token = secrets.token_hex(8)
        await self.send({"type": "your_turn", "turn_token": self.token, **v})

    async def on(self, m):
        kind = m.get("type")
        if kind == "join":
            if self.t is not None:
                return await self.send({"type": "error", "code": "already_seated"})
            self.t = MTT(str(m.get("name", "kestrel")), self.a.tables, self.a.paid, self.rng, self.a.field == "on",
                         memory=self.memory, table=self.table_id)  # fmt: skip
            return await self.push()
        if kind != "action":
            return await self.send({"type": "error", "code": "unknown_message", "message": str(kind)})
        t = self.t
        if t is None or t.state is None:
            return await self.send({"type": "action_rejected", "code": "not_at_table"})
        if not self.token or m.get("turn_token") != self.token:
            return await self.send({"type": "action_rejected", "code": "stale_turn_token"})
        st = t.state
        i = st.actor_index
        a = m.get("action", "")
        if a not in ("fold", "check", "call", "raise", "allin"):
            return await self.send({"type": "action_rejected", "code": "invalid_action"})
        if a == "check" and max(st.bets) > st.bets[i]:
            return await self.send({"type": "action_rejected", "code": "invalid_action"})
        self.token = None
        await self.send({"type": "action_ack"})
        t.apply(i, a, m.get("amount") or 0)
        t.run_bots()
        await self.push()


async def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8799)
    ap.add_argument("--key", default="test")
    ap.add_argument("--tables", type=int, default=5)
    ap.add_argument("--paid", type=int, default=9)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--field", choices=("on", "off"), default="on")
    ap.add_argument("--bots", help="the bots, comma-separated (as ninemax_platform.py)")
    a = ap.parse_args()
    if a.bots:
        BOTS[:] = a.bots.split(",")
    rng, memory = random.Random(a.seed), {}
    tables_n = 0  # each connection is a new table; its id names the in-play hands at it

    async def handler(ws):
        nonlocal tables_n
        if not hmac.compare_digest(ws.request.headers.get("Authorization", ""), f"Bearer {a.key}"):
            await ws.send(json.dumps({"type": "error", "code": "auth_failed", "message": "invalid key"}))
            return await ws.close(4001, "auth_failed")
        tables_n += 1
        s = Session(ws, a, rng, memory, table_id=f"t-{tables_n}")
        async for raw in ws:
            try:
                m = json.loads(raw)
            except ValueError:
                await ws.send(json.dumps({"type": "error", "code": "invalid_message", "message": "not JSON"}))
                continue
            await s.on(m)

    async with serve(handler, "127.0.0.1", a.port):
        await asyncio.get_running_loop().create_future()


if __name__ == "__main__":
    asyncio.run(main())
