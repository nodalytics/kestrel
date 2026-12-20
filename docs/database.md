# The database

Every hand Kestrel plays, at a platform's table or a practice table, goes into one SQLite file,
`~/.local/share/kestrel/kestrel.db` (`db` in the settings to move it, `"db": false` to turn it off), with its session
and the opponents' statistics. Each session's `hands.jsonl` and `summary.json` are still written as an export.

| Table | Rows |
|---|---|
| `sessions` | one per session or practice table: kind, connector, model, solver, folder, start and end, `summary` (JSON) |
| `hands` | one per hand: session, order, connector, the platform's hand id, model, solver, `result_bb`, and `data`, the whole record (JSON) |
| `opponents` | one per platform and username: hands and `stats` (JSON: VPIP, raise, 3-bet, fold to c-bet, ...) |
| `spots` | one per decision at a 9-max table: its hand, model, street, position, the move played, and `vec`, the network's embedding of the spot (128 numbers, length 1) |

```
kestreld db stats                                  # how much it holds
kestreld db sessions                               # every session, newest first, with hands and bb/100
kestreld db import ~/.local/share/kestrel/sessions # history recorded before the database (each folder once)
sqlite3 ~/.local/share/kestrel/kestrel.db "SELECT json_extract(data, '$.hole'), json_extract(data, '$.action'),
  result_bb FROM hands WHERE connector = 'testplatform' ORDER BY result_bb LIMIT 10"   # the biggest losses
```

Over the API: `GET /v1/db` (counts), `GET /v1/db/sessions?limit=&offset=`, `GET /v1/hands?session=&connector=&limit=&offset=`.

**Similar spots and opponent profiles.** `GET /v1/spots/similar?spot=ID&k=10`, or `"similar": k` in a `POST /v1/decide`,
returns the stored spots the network sees as most alike (cosine similarity of its embeddings), with how Kestrel
played them and the result; the desktop app's Spot study tab lists them under its answer. Each opponent gets the
closest player type (nit, tag, lag, maniac, station, loose-passive) by cosine similarity of their statistics, shown
from 30 hands in the HUD line and the Opponents tab, and `GET /v1/opponents?platform=P&player=U` adds the players
met before who play most like them. Both are for study: Kestrel's play does not change on them
([design](design.md#embeddings-and-similarity-2026-11-16)).
The database uses write-ahead logging, so it can be read (sqlite3, a notebook) while Kestrel plays. SQLite is built
into Kestrel, so there is nothing to install.

**Collusion:** `GET /v1/collusion?connector=C` (or `kestreld db collusion C`) looks for soft play between pairs of the other players at Kestrel's tables, from the whole-table records: fewer bets into a partner and more folds to a partner's bets than both players' own styles predict, in both directions, Holm-corrected. See [design.md](design.md#collusion-2026-11-29).
