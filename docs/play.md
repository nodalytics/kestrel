# Playing

Playing on platforms through connectors, 9-max tables, search, multi-table tournaments, advice for one spot, and the
web app. The models are in [models.md](models.md), the connector format in [design.md](design.md#connector-files).

## Commands

```
kestreld check connectors/slumbot.yaml        # what it talks to and which KESTREL_* variables it reads
kestreld play connectors/slumbot.yaml --hands 1000 --out sessions/slumbot --pack pack
kestreld list                                          # every connector in ~/.config/connectors
kestreld connectors add my-platform.yaml               # check a file and add it to your connectors ([--replace])
kestreld connectors list                               # Kestrel's own and yours;  kestreld connectors remove NAME
kestreld play connectors/slumbot.yaml --hands 100 --out sessions/ts --pack pack \
    --solver texassolver --texassolver tools/TexasSolver/build/console_solver \
    --texassolver-resources tools/TexasSolver/resources   # model + solver: the blueprint with TexasSolver
kestreld serve --pack pack --connectors connectors --web kestrel/web --assets assets
                                                       # the web app at http://127.0.0.1:8790/ with live tables
```

## Short heads-up stacks

The default heads-up pack is trained at 200bb. A pack trained shallower (a 20bb blueprint, kestrel-research
`results/2026-12-25-hu20.md`) goes in a folder under `packs/` beside the data pack, for example `packs/hu20`. It needs
the data pack's card abstraction. It is listed as `hu-blueprint-hu20`, with its depth.

When `hu-blueprint` plays a hand with an effective stack of at most 40bb, the 20bb pack plays it instead. This covers
`/v1/decide`, a connector session and the tournament practice table's heads-up switch. The switch point is a setting:
`kestreld serve --hu-short-bb N`, `kestreld play --hu-short-bb N`, or `hu_short_bb` in `settings.json`; `0` turns
it off. A connector's game fixes the stack, so its session picks once at the start. The tournament switch picks hand by
hand, from the smaller of the two stacks.

The 40bb default sits between the two depths: a hand at 40bb is twice the short tree's depth and a fifth of the deep
one's. Naming a pack (`--model hu-blueprint-hu20`) always plays that pack. A heads-up practice table deals at its models'
depth, so two models trained at different depths cannot share one.

## 9-max tables

**9-max tables.** A table connector (`codec: structured`) is played by a 9-max model at 2–9 handed tables, any bet sizes. The test platform is a PokerKit tournament against rule bots on this computer:

```
uv run --with pokerkit==0.7.7 python testplatform/ninemax_platform.py &       # 127.0.0.1:8793
kestreld play connectors/testplatform.yaml --model models/ninemax/nm51 \
    --tournaments 20 --hands 100000 --out sessions/test9 --pack pack
kestreld play connectors/testplatform.yaml --model models/ninemax/nm25 --solver search \
    --search-samples 1024 --tournaments 20 --hands 100000 --out sessions/test9s --pack pack
```

## Search

**Search** (`--solver search` or `search-robust`, or the Solver box of a new 9-max table) plays nm25 with search at
decision time, before the flop and in pots of up to three players after it: about 2 s a decision on 8 cores at the
default 1,024 deals (`search_samples` in the settings, 1,024 to 4,096: with 256 deals search lost 5-6.5 bb/100 to
the plain network, because its estimates of each move's value are too noisy), 3× that for `search-robust`. Without it, a 9-max table plays
the network's own policy.

Search assumes every opponent plays like the network. That holds against strong, balanced players (+4 to +6 bb/100
over the plain network against nm25-like tables) and fails against loose ones: on the test platform's calling
stations it lost -96.5 bb/100 where the plain network won +75.5. Against unknown or loose opponents use the plain
network, `search-exploit` (plays each opponent as its profile says) or `search-robust`.

## Multi-table tournaments

**Multi-table tournaments** (2026-12-02). A tournament connector can also say how many players are left in the whole tournament and their stacks (`players_left`, `field_stacks` or `average_stack`), with `payouts` as the whole tournament's ladder. Kestrel then takes ICM over the field rather than over its own table: it works out what each finishing place at its table is worth in the whole tournament and plays the table with those payouts (`field_icm` in `kestrel/src/core/icm.rs`; at the final table that is the ladder itself). `kestrel_field_icm_check` checks it against drawing the whole field's finishing order, and checks that the table's view stays within 1-5% of the spread of equities over the field (a 45-player field two tables from the final, the bubble, 900 left with 135 paid), at under 80 ms a table, once a hand. The test platform has a multi-table mode (5 tables of 9 by default, tables broken and balanced as players bust):

```
uv run --with pokerkit==0.7.7 python testplatform/mtt_platform.py --tables 5 --paid 9 &      # 127.0.0.1:8794
kestreld play connectors/testplatform-mtt.yaml --model models/ninemax/nm51 \
    --tournaments 20 --hands 100000 --out sessions/mtt --pack pack
```

The same tournaments over a WebSocket, with no polling (2026-12-05): the platform pushes Kestrel's next turn, or the end of its tournament, after every move.

```
uv run --with pokerkit==0.7.7 --with websockets==14.1 python testplatform/mtt_ws_platform.py --key test &   # 127.0.0.1:8799
KESTREL_TESTWS_KEY=test kestreld play connectors/testplatform-mtt-ws.yaml --model models/ninemax/nm51 \
    --tournaments 20 --hands 100000 --out sessions/mtt-ws --pack pack
```

Each decision in the session log records `field_players`, the field it was played over. Without the field's fields, or with `game: {field_icm: off}` in the connector, a tournament is played as a single table, as before. Measured against that on the test platform with nm51, field ICM was not better: −0.016 [−0.031, −0.000] of the prize pool a tournament with 45 players paying 9, +0.011 [−0.007, +0.028] with 90 paying 14. It cashes less often and finishes high more often (it plays for chips, where the single-table view plays every table as a final table), which against these rule bots evens out. Against a field of nm51 networks it did worse, −0.0068 [−0.0157, +0.0021] ([design.md](design.md#connector-files)).

## Other connectors

Other connectors: `pokerpi.yaml` (a self-hosted bot tournament server, long polling), `testplatform-ws.yaml` (the test platform over a WebSocket, speaking Open Poker's protocol: `uv run --with pokerkit==0.7.7 --with websockets==14.1 python testplatform/ws_platform.py`) and `openpoker.yaml` (a draft until the account exists). The connector format is in [design.md](design.md#connector-files).

## Advice for one spot

Advice for one spot, in the platform's own chips (`to` is the street total):

```
curl -s -X POST http://127.0.0.1:8790/v1/decide -H 'Content-Type: application/json' -d '{"game": "ninemax",
  "players": [{"id": "a", "stack": 1500}, {"id": "me", "stack": 900}, {"id": "c", "stack": 2200}],
  "button": "a", "me": "me", "sb": 25, "bb": 50, "ante": 50, "hole": ["Ah", "Kd"],
  "actions": [{"player": "a", "street": 0, "kind": "raise", "to": 125}], "payouts": [0.5, 0.3, 0.2]}'
```

Add `"solver": "search"` (or `search-robust`, and optionally `"samples": 512`) to search the spot; each option then
also carries `q_bb`, its searched value in big blinds of ICM equity, and the answer says `searched`, `samples` and
`ess` (the effective number of deals after weighting by the opponents' moves).

In a multi-table tournament add `"players_left"` and `"field_stacks"` (or `"average_stack"`), with `"payouts"` as the whole tournament's ladder; the answer then carries `field_players`, and each seat in `view` its `field_icm`, its expected prize over the field.

## The web app and the desktop app

The web app shows every running table live, each on its own screen. Switch screens with tabs or keys `1`–`9`, press `g` for a grid of all tables, `n` to start a new table and `t` to change theme. Each screen shows:
- the cards, the pot and the betting as it happens;
- Kestrel's decision, with its probabilities;
- the session's results.

`kestrel-app` (built beside `kestreld`) shows the same tables in a native window, drawn live, with a grid of all of
them and your moves at a practice seat. It installs models, checks and adds connectors, and is the admin for
Kestrel's settings: ports, LAN access and its token, the default model, 9-max search deals per decision, TexasSolver
and folders, saved to `settings.json` and applied by restarting the server. It starts Kestrel itself when it isn't
running. `kestrel-app --tab settings` opens on a tab.

## Restarting a session, resetting a practice table

**Restart a play session** (2026-12-24): Restart beside Stop on a session's panel in the web app, Restart session
in the desktop app, or `POST /v1/sessions/{id}/restart`. It is a stop and a start: the session ends, and a new one
starts with the same venue, model, solver and number of hands. The new session has its own id, its own session row
and hand count, and its own line in Results. The old session's hands stay in history and its row is marked ended.
The reply is `{"id": new, "restart": old, "config": the request body both were started with}`.

On Slumbot this changes very little. Slumbot has no lasting table: every hand is a fresh deal at 200bb each, with no
running stacks and no blinds that go up. So there is nothing on Slumbot's side to reset, and Slumbot does not mind;
a restart looks to it like a new connection playing new hands. The same restart works on the test platforms.

Restart is only for study and bot platforms reached over HTTP or WebSocket. It is refused (400) for a desktop or VNC
connector, for a connector that says `real_money: true`, and for any transport Kestrel does not recognise; the
button is not shown for them (`GET /v1/connectors` gives `restart` for each connector). A practice table is not
restarted either: it has its own Reset.

**Reset a practice table** (Reset in either app, or `POST /v1/practice/{id}/reset`): the same table again with the
same settings under a new id, so fresh stacks and blinds from the first level. The old table's hands stay in the
database, as with a restart.
