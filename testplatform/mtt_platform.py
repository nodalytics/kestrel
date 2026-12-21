"""A multi-table tournament platform for testing Kestrel's field ICM (connectors/testplatform-mtt.yaml), 2026-12-02.

The 9-max test platform's tables and rule bots (ninemax_platform.py), several at once: every player starts with the
same stack, the client plays one table and, between its hands, every other table plays a hand of bots. Busted
players take places from the bottom (a bigger stack before the hand finishes higher); tables are broken when the
others have the seats for their players, and balanced so no two differ by more than one; the last table is the final
table. A top-heavy ladder pays the top --paid places. Binds 127.0.0.1 only.

  POST /join, GET /state, POST /act as ninemax_platform.py; the view adds players_left, field (every stack left, this
  table's included, at the start of the hand), tables, and payouts (the ladder for the places still to be paid,
  first place first; the prize on finishing is the ladder's share for that place).

Usage: uv --project research run python kestrel/testplatform/mtt_platform.py [--port 8794] [--tables 5] [--paid 9]
           [--seed 1] [--field off]   (--field off: the view leaves out the field, as a single table would show it)
"""

import argparse
import random
import secrets
import threading

from ninemax_platform import AUTO, BOTS, NoLimitTexasHoldem, Tournament, serve
from pokerkit import Mode

START = 600  # chips each, 30 big blinds at the first level


def ladder_of(paid):
    """A top-heavy ladder for places 1..paid, shares of 1 (kestrel_field_icm_check uses the same)."""
    w = [(k + 1) ** -0.9 for k in range(paid)]
    return [x / sum(w) for x in w]


def deal(t, order):
    """Start a hand at table t (a Tournament) with players in action order."""
    n = len(order)
    t.hands += 1
    bb = t.bb()
    t.order, t.sb_, t.bb_, t.ante = order, bb // 2, bb, bb
    t.start = {p: t.chips[p] for p in order}
    t.actions = []
    t.state = NoLimitTexasHoldem.create_state(
        AUTO, False, {1: t.ante}, (bb // 2, bb), bb, [t.chips[p] for p in order], n, mode=Mode.TOURNAMENT
    )
    t.board_seen = 0


def action_order(ring, button):
    n = len(ring)
    if n == 2:
        return [ring[(button + 1) % n], ring[button]]  # PokerKit: BB first, then the button
    return [ring[(button + 1 + k) % n] for k in range(n)]


class BotTable(Tournament):
    """One of the other tables: bots only, a hand at a time, chips shared with the tournament."""

    def __init__(self, ring, mtt):
        self.table = None  # the client's table carries the id; a bot table is never shown
        self.mtt, self.use_ante, self.outbox, self.board_seen, self.last = mtt, True, None, 0, None
        self.memory, self.rng, self.kind, self.chips, self.names = mtt.memory, mtt.rng, mtt.kind, mtt.chips, mtt.names
        self.ring, self.me, self.places, self.state, self.hands = ring, None, {}, None, 0
        self.button = self.rng.randrange(len(ring))

    def bb(self):
        return self.mtt.bb()

    def bot_payouts(self):
        return self.mtt.ladder[: len(self.mtt.alive())]

    def play_hand(self):
        if len(self.ring) < 2:
            return
        self.button %= len(self.ring)
        deal(self, action_order(self.ring, self.button))
        while self.state.status and self.state.actor_index is not None:
            self.apply(self.state.actor_index, *self.bot(self.state.actor_index))
        self.finish_hand()


class MTT(Tournament):
    """The client's tournament: its own table is self.ring; the other tables are self.others."""

    def __init__(self, name, tables, paid, rng, field=True, outbox=None, memory=None, table=None):
        self.table = table  # this table's id: it names the in-play hands Kestrels share at it
        self.use_ante, self.outbox, self.board_seen, self.last = True, outbox, 0, None
        self.memory = memory if memory is not None else {}
        self.rng, self.me, self.field_on = rng, name, field
        n = 9 * tables
        self.names = [name] + [f"{BOTS[k % len(BOTS)]}{k}" for k in range(1, n)]
        self.kind = {p: p.rstrip("0123456789") for p in self.names[1:]}
        rng.shuffle(self.names)
        self.entrants, self.ladder = n, ladder_of(paid)
        self.chips = {p: START for p in self.names}
        rings = [self.names[k * 9 : (k + 1) * 9] for k in range(tables)]
        mine = next(r for r in rings if name in r)
        self.ring = list(mine)
        self.others = [BotTable(list(r), self) for r in rings if r is not mine]
        self.button, self.hands, self.places, self.state = rng.randrange(9), 0, {}, None
        self.before = dict(self.chips)  # stacks before the last round of hands: busts on the same round by these
        self.new_hand(first=True)

    def bb(self):
        return 20 * round(1.5 ** (self.hands // 10))  # blinds rise every 10 of the client's hands

    def bot_payouts(self):
        return self.ladder[: len(self.alive())]

    def alive(self):
        return [p for p in self.names if p not in self.places]

    def tables(self):
        return [self.ring] + [t.ring for t in self.others]

    def bust(self):
        """Busted players take the lowest places left, the bigger stack before the round finishing higher."""
        out = sorted((p for p in self.alive() if self.chips[p] <= 0), key=lambda p: self.before[p])
        left = len(self.alive())
        for k, p in enumerate(out):
            self.places[p] = left - k
        for r in self.tables():
            r[:] = [p for p in r if p not in self.places]
        left = self.alive()
        if len(left) == 1:
            self.places[left[0]] = 1

    def balance(self):
        """Break a table when the others have the seats; then no two tables differ by more than one player."""
        self.others = [t for t in self.others if t.ring]
        while self.others and len(self.alive()) <= 9 * len(self.others):  # one table fewer is enough
            t = min(self.others, key=lambda t: len(t.ring))
            self.others.remove(t)
            for p in t.ring:
                dest = min(self.tables(), key=len)
                dest.insert(self.rng.randrange(len(dest) + 1), p)
        while True:
            rs = self.tables()
            big, small = max(rs, key=len), min(rs, key=len)
            if len(big) - len(small) <= 1:
                break
            movable = [p for p in big if p != self.me]
            p = self.rng.choice(movable)
            big.remove(p)
            small.insert(self.rng.randrange(len(small) + 1), p)

    def new_hand(self, first=False):
        while True:
            if not first:  # between the client's hands every other table plays one
                for t in self.others:
                    t.play_hand()
            first = False
            self.bust()
            self.before = dict(self.chips)
            if self.me in self.places:
                self.state = None
                return
            self.balance()
            if len(self.ring) < 2:  # should not happen while others are alive; play the others on
                continue
            self.button %= len(self.ring)
            deal(self, action_order(self.ring, self.button))
            self.out({"type": "hand_start", "hand_id": f"h-{self.hands}"})
            self.run_bots()
            if self.state is not None:
                return

    def finish_hand(self):
        super().finish_hand()  # the client's table: chips, the planted behaviours, the hand's history, the button

    def view(self):
        left = self.alive()
        if self.me in self.places:
            p = self.places[self.me]
            return {"you": self.me, "table": self.table, "finished": True, "place": p,
                    "prize": self.ladder[p - 1] if p <= len(self.ladder) else 0,
                    "chips": self.chips.get(self.me, 0), "hands": self.hands,
                    "entrants": self.entrants}  # fmt: skip
        v = Tournament.view(self)
        v["payouts"] = self.ladder[: len(left)]
        if self.field_on:
            v["players_left"] = len(left)
            v["field"] = sorted(self.chips[p] for p in left)
            v["tables"] = len(self.tables())
        return v


class Platform:
    def __init__(self, tables, paid, seed, field):
        self.tables, self.paid, self.field = tables, paid, field
        self.rng, self.lock, self.t, self.memory = random.Random(seed), threading.Lock(), {}, {}
        self.tables_n = 0  # each join makes a new table; its id names the in-play hands at it

    def handle(self, method, path, q, body):
        with self.lock:
            if method == "POST" and path == "/join":
                tok = secrets.token_hex(8)
                self.tables_n += 1
                self.t[tok] = MTT(str(body.get("name", "kestrel")), self.tables, self.paid, self.rng, self.field,
                                  memory=self.memory, table=f"t-{self.tables_n}")  # fmt: skip
                return {"token": tok}
            t = self.t.get(q.get("token", [""])[0] if method == "GET" else body.get("token", ""))
            if t is None:
                return {"error": "unknown token"}
            if method == "GET" and path == "/state":
                return t.view()
            if method == "POST" and path == "/act":
                st = t.state
                if st is None or st.actor_index is None or t.order[st.actor_index] != t.me:
                    return {"error": "not your turn"}
                a = body.get("action", "")
                if a not in ("fold", "check", "call", "raise", "allin"):
                    return {"error": "unknown action " + a}
                if a == "check" and max(st.bets) > st.bets[st.actor_index]:
                    return {"error": "cannot check facing a bet"}
                t.apply(st.actor_index, a, body.get("amount") or 0)
                t.run_bots()
                return {"ok": True}
            return {"error": "no route"}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8794)
    ap.add_argument("--tables", type=int, default=5)
    ap.add_argument("--paid", type=int, default=9)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--field", choices=("on", "off"), default="on")
    ap.add_argument("--bots", help="the bots, comma-separated (as ninemax_platform.py)")
    a = ap.parse_args()
    if a.bots:
        BOTS[:] = a.bots.split(",")
    serve(Platform(a.tables, a.paid, a.seed, a.field == "on"), a.port)


if __name__ == "__main__":
    main()
