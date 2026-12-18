"""A seeded heads-up no-limit platform speaking Slumbot's API (POST new_hand, act; ACPC action strings), for comparing
heads-up sessions end to end: the same requests always get the same replies. Blinds 50/100, 200bb reset every hand,
seats alternating; the opponent is a random rule bot. Showdowns are ranked by pokerkit.

Usage: python acpc_platform.py [--port 8796] [--seed 1]; connector: slumbot.yaml with base_url
http://127.0.0.1:PORT/api/ (and no rate limit)."""

import argparse
import json
import random
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from pokerkit import StandardHighHand

SB, BB, STACK = 50, 100, 20000
RANKS, SUITS = "23456789TJQKA", "cdhs"


class Hand:
    def __init__(self, rng, client_pos):
        self.rng, self.client_pos = rng, client_pos  # client_pos 1: the client is the small blind
        deck = [r + s for r in RANKS for s in SUITS]
        rng.shuffle(deck)
        self.client_hole, self.bot_hole, self.cards = deck[0:2], deck[2:4], deck[4:9]
        self.street, self.action, self.over, self.winnings = 0, "", False, None
        self.total = {0: 0, 1: 0}  # chips in the hand, by seat (0 big blind, 1 small blind)
        self.street_in = {0: BB, 1: SB}
        self.total[0], self.total[1] = BB, SB
        self.to_act, self.last_raise, self.acted = 1, BB, set()
        self.showdown = False

    def board(self):
        return self.cards[: (0, 3, 4, 5)[self.street]]

    def legal(self, seat, a):
        other = 1 - seat
        owe = self.street_in[other] - self.street_in[seat]
        left = STACK - self.total[seat]
        if a == "f":
            return owe > 0
        if a in ("k", "c"):
            return (owe == 0) == (a == "k")
        if a.startswith("b") and a[1:].isdigit():
            n = int(a[1:])
            add = n - self.street_in[seat]
            if add <= owe or add > left:
                return False
            return n - self.street_in[other] >= self.last_raise or add == left
        return False

    def apply(self, seat, a):
        other = 1 - seat
        self.action += a
        if a == "f":
            self.finish(winner=other)
            return
        if a == "c":
            add = min(self.street_in[other] - self.street_in[seat], STACK - self.total[seat])
            self.street_in[seat] += add
            self.total[seat] += add
        if a.startswith("b"):
            n = int(a[1:])
            self.last_raise = max(self.last_raise, n - self.street_in[other])
            self.total[seat] += n - self.street_in[seat]
            self.street_in[seat] = n
            self.acted = set()
        self.acted.add(seat)
        self.to_act = other
        level = self.street_in[0] == self.street_in[1]
        allin = STACK in (self.total[0], self.total[1])
        if a == "c" and allin:
            while self.street < 3:
                self.street += 1
                self.action += "/"
            self.finish(winner=None)
        elif level and len(self.acted) == 2:
            if self.street == 3:
                self.finish(winner=None)
            else:
                self.street += 1
                self.action += "/"
                self.street_in = {0: 0, 1: 0}
                self.to_act, self.last_raise, self.acted = 0, BB, set()

    def finish(self, winner):
        me = self.client_pos
        if winner is None:
            self.showdown = True
            board = "".join(self.cards)
            mine = StandardHighHand.from_game("".join(self.client_hole), board)
            theirs = StandardHighHand.from_game("".join(self.bot_hole), board)
            winner = me if mine > theirs else 1 - me if theirs > mine else -1
        self.over = True
        self.winnings = 0 if winner == -1 else self.total[1 - me] if winner == me else -self.total[me]

    def bot(self):
        seat = 1 - self.client_pos
        while not self.over and self.to_act == seat:
            other = 1 - seat
            owe = self.street_in[other] - self.street_in[seat]
            pot = self.total[0] + self.total[1]
            r = self.rng.random()
            sizes = [
                self.street_in[other] + max(owe + pot // 2, self.last_raise),
                STACK - self.total[seat] + self.street_in[seat],
            ]
            bet = "b" + str(sizes[0] if r < 0.22 else sizes[1])
            if r < 0.27 and self.legal(seat, bet):
                a = bet
            elif owe > 0 and r < 0.42:
                a = "f"
            else:
                a = "c" if owe > 0 else "k"
            self.apply(seat, a)

    def view(self, token):
        out = {"token": token, "action": self.action, "client_pos": self.client_pos, "hole_cards": self.client_hole,
               "board": self.board()}  # fmt: skip
        if self.over:
            out["winnings"] = self.winnings
            if self.showdown:
                out["bot_hole_cards"] = self.bot_hole
        return out


class Platform:
    def __init__(self, seed, refuse=0.0, refuse_calls=0.0):
        self.rng, self.hands, self.n = random.Random(seed), {}, 0
        self.refuse_calls = refuse_calls
        self.refuse, self.refuse_rng = refuse, random.Random(seed + 1)  # its own stream: the deals stay the same

    def handle(self, path, body):
        if path == "/api/new_hand":
            self.n += 1
            tok = body.get("token") or f"t{self.n}"
            h = Hand(self.rng, self.n % 2)
            self.hands[tok] = h
            h.bot()
            return h.view(tok)
        if path == "/api/act":
            tok = body.get("token", "")
            h = self.hands.get(tok)
            if h is None:
                return {"error_msg": "unknown token"}
            a = str(body.get("incr", ""))
            if self.refuse_rng.random() < (self.refuse if a.startswith("b") else self.refuse_calls):
                return {"error_msg": f"refused {a}"}  # a platform turning down a legal move: the fallback path
            if h.over or h.to_act != h.client_pos or not h.legal(h.client_pos, a):
                return {"error_msg": f"illegal action {a}"}
            h.apply(h.client_pos, a)
            h.bot()
            return h.view(tok)
        return {"error_msg": "no route"}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8796)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--refuse-calls", type=float, default=0.0, help="the fraction of checks and calls refused")
    ap.add_argument("--refuse", type=float, default=0.0, help="the fraction of bets and raises refused")
    a = ap.parse_args()
    p = Platform(a.seed, a.refuse, a.refuse_calls)

    class H(BaseHTTPRequestHandler):
        def do_POST(self):
            n = int(self.headers.get("Content-Length") or 0)
            try:
                body = json.loads(self.rfile.read(n) or b"{}")
            except ValueError:
                body = {}
            out = json.dumps(p.handle(self.path, body if isinstance(body, dict) else {})).encode()
            print(self.path, json.dumps(body), out.decode(), flush=True)  # the request log: replay order
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)

        def log_message(self, *args):
            pass

    ThreadingHTTPServer(("127.0.0.1", a.port), H).serve_forever()


if __name__ == "__main__":
    main()
