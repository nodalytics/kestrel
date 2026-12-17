"""Synthetic table records for comparing the Rust port's connectors with the C++ (behaviour, profile, opponents,
store): python3 connectors_fixtures.py N OUT.json [SEED]. Players with styles, a colluding pair that does not bet into
each other, shown cards and boards, and a few malformed records and cards on purpose."""

import json
import random
import sys

RANKS, SUITS = "23456789TJQKA", "cdhs"
# name: (vpip, raise share, post-flop aggression, fold to a bet)
STYLES = {
    "nit1": (0.13, 0.7, 0.45, 0.6),
    "nit2": (0.15, 0.7, 0.4, 0.55),
    "tag1": (0.2, 0.8, 0.55, 0.5),
    "tag2": (0.22, 0.75, 0.5, 0.45),
    "lag1": (0.33, 0.8, 0.6, 0.4),
    "maniac": (0.6, 0.75, 0.75, 0.25),
    "station1": (0.5, 0.1, 0.15, 0.15),
    "station2": (0.45, 0.12, 0.2, 0.2),
    "fish": (0.4, 0.25, 0.3, 0.45),
    "colA": (0.3, 0.6, 0.5, 0.4),
    "colB": (0.3, 0.6, 0.5, 0.4),
    "rare": (0.25, 0.5, 0.4, 0.4),
}
PARTNERS = {("colA", "colB"), ("colB", "colA")}


def hand(r, me):
    pool = [p for p in STYLES if p != "rare" or r.random() < 0.05]
    players = r.sample(pool, r.randint(5, min(8, len(pool))))
    if r.random() < 0.85:
        players.insert(r.randrange(len(players) + 1), me)
    acts, folded, last_aggr = [], set(), None
    for street in range(4):
        live = [p for p in players if p not in folded]
        if len(live) < 2:
            break
        bet = street == 0
        last_aggr = None
        for p in live:
            if p in folded:
                continue
            if p == me:
                kind = r.choice(["check", "call", "bet", "fold"] if street else ["call", "raise", "fold"])
            else:
                vpip, rs, ag, fd = STYLES[p]
                soft = last_aggr is not None and (p, last_aggr) in PARTNERS
                if street == 0:
                    kind = ("raise" if r.random() < rs else "call") if r.random() < vpip else "fold"
                    if kind == "raise" and r.random() < 0.05:
                        kind = "allin"
                elif bet:
                    kind = (
                        "fold" if r.random() < (0.85 if soft else fd) else ("raise" if r.random() < ag / 3 else "call")
                    )
                else:
                    partner_in = any((p, q) in PARTNERS for q in live if q not in folded)
                    kind = "bet" if r.random() < (ag * 0.3 if partner_in else ag) else "check"
            if kind == "fold":
                folded.add(p)
            if kind in ("bet", "raise", "allin"):
                bet, last_aggr = True, p
            acts.append({"player": p, "street": street, "kind": kind})
    deck = [r_ + s for r_ in RANKS for s in SUITS]
    r.shuffle(deck)
    reached = max((a["street"] for a in acts), default=0)
    board = deck[: [0, 3, 4, 5][reached]] if r.random() < 0.95 else deck[:5]
    live = [p for p in players if p not in folded]
    shown, k = {}, 5
    if reached == 3 and len(live) >= 2:
        for p in live:
            if r.random() < 0.8:
                shown[p] = deck[k : k + 2]
                k += 2
    if shown and r.random() < 0.03:  # a bad card: the bluff read is skipped
        shown[next(iter(shown))] = ["Xx", "2c"]
    if r.random() < 0.02:  # a one-card show
        shown[players[0]] = deck[k : k + 1]
    table = {"players": players, "me": me, "actions": [[a["player"], a["street"], a["kind"]] for a in acts]}
    if r.random() < 0.02:  # malformed action rows the collusion read must skip
        table["actions"].insert(0, ["x", "one", "bet"])
        table["actions"].append(["y", 2])
    if r.random() < 0.01:  # a float street, read as its integer
        table["actions"] = [
            [a[0], float(a[1]), a[2]] if len(a) == 3 and isinstance(a[1], int) else a for a in table["actions"]
        ]
    return {"players": players, "acts": acts, "shown": shown, "board": board, "me": me, "table": table}


def main():
    n, out = int(sys.argv[1]), sys.argv[2]
    r = random.Random(int(sys.argv[3]) if len(sys.argv) > 3 else 7)
    hands = []
    for i in range(n):
        h = hand(r, "kestrel")
        h["platform"] = ["testplatform", "slumbot", "openpoker"][0 if r.random() < 0.7 else r.randrange(1, 3)]
        h["record"] = {
            "connector": h["platform"],
            "hand_id": f"h{i}" if r.random() < 0.8 else i,
            "model": "nm51",
            "solver": "search" if r.random() < 0.5 else None,
            "table": h["table"],
        }
        if r.random() < 0.9:
            h["record"]["result_bb"] = round(r.gauss(0, 8), 3)
        h["spots"] = [
            {
                "street": s,
                "pos": r.choice(["BTN", "SB", "BB", "UTG"]),
                "chose": r.choice(["fold", "call", "raise to 2.5"]),
                "vec": [round(r.gauss(0, 1), 6) for _ in range(128 if r.random() < 0.95 else 64)],
            }
            for s in range(r.randint(0, 3))
        ]
        hands.append(h)
    json.dump({"hands": hands}, open(out, "w"))


if __name__ == "__main__":
    main()
