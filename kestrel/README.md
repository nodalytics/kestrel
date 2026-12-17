<p align="center"><img src="assets/logo.svg" width="112" alt="Kestrel"></p>

# Kestrel

Kestrel is the C++ poker advisor and self-playing bot (phase D). It covers 9-max tournaments, with heads-up as a second mode. It plays by itself on platforms that offer a bot API, through connectors described in a file. It serves REST, WebSocket, TCP and MCP on `127.0.0.1`, with a web page and a Qt app on top.

Design, boundary and order of work: [`docs/design.md`](docs/design.md). Kestrel stands alone at the repo root; the
research that feeds it (training, the models, the Python reference) is in `research/`.

## Start it

Double-click `kestreld` (`kestreld.exe` on Windows) in the release's `bin/` folder, or run it with no arguments. It starts the app and opens it in your browser. If it's already running, it just opens it. On Linux, `share/kestrel/install-desktop.sh` adds Kestrel to the applications menu.

It finds its web app, logo and connectors next to itself, and your own connectors and models in `~/.config/kestrel/connectors` and `~/.local/share/kestrel/models`. The heads-up data pack goes in `~/.local/share/kestrel/pack`, or set `KESTREL_PACK`. It stores the strategy in 8 bits (`avg.u8`); against training's 32-bit `avg.f32` that moves a decision by 0.066% on average and at most 0.94%, below the 5% under which Kestrel drops an action anyway, so releases ship the 8-bit file. Put `avg.f32` in the pack folder and Kestrel reads it instead.

**From other devices on your network:** Kestrel listens on all interfaces (0.0.0.0) when started by a double-click, `kestreld start` or the desktop app. The "On your network" button shows the links to open on a phone or another PC. Each link carries an access token, and devices without it are refused. The WebSocket and TCP interfaces stay on this computer. For this computer only, put `{"lan": false}` in `~/.config/kestrel/settings.json` (or untick it in the desktop app's Settings); `kestreld serve` listens on the network too; `--lan off` keeps it to this computer.

## Talk to it

Kestrel serves the same methods on four interfaces, all on this computer:

| Interface | Address |
|---|---|
| REST | `http://127.0.0.1:8790/v1/...` |
| WebSocket | `ws://127.0.0.1:8791/`: JSON-RPC 2.0; send `{"method": "subscribe"}` for the live events |
| TCP | `127.0.0.1:8792`: one JSON-RPC request per line |
| MCP | `kestreld mcp`: for LLMs and agents |

`POST /v1/icm {stacks, payouts, model}` gives prize equity under ICM (`mh`, Malmuth-Harville, what the networks read) or Malmuth-Weitzman (`mw`), for analysis. The methods are `health`, `list_connectors`, `list_engines`, `start_session`, `list_sessions`, `session_status`, `stop_session`, `start_practice`, `practice_act`, `decide` and `icm_equity`. `GET /v1/events` streams the live events (server-sent events; `Last-Event-ID` or `?from=N` resumes after event N), and `GET /v1/network` gives the access links for other devices (on this computer only). Finished, stopped and failed tables stay listed in `/v1/sessions`, the newest 50 of them; older ones are dropped when a table starts (their hands stay in the session folders and the database). To add Kestrel to Claude Code: `claude mcp add kestrel -- /path/to/kestreld mcp`.

## Play

```
kestreld check kestrel/connectors/slumbot.yaml        # what it talks to and which KESTREL_* variables it reads
kestreld play kestrel/connectors/slumbot.yaml --hands 1000 --out sessions/slumbot --pack research/blueprint/pack
kestreld list                                          # every connector in ~/.config/kestrel/connectors
kestreld connectors add my-platform.yaml               # check a file and add it to your connectors ([--replace])
kestreld connectors list                               # Kestrel's own and yours;  kestreld connectors remove NAME
kestreld play kestrel/connectors/slumbot.yaml --hands 100 --out sessions/ts --pack research/blueprint/pack \
    --solver texassolver --texassolver tools/TexasSolver/build/console_solver \
    --texassolver-resources tools/TexasSolver/resources   # model + solver: the blueprint with TexasSolver
kestreld serve --pack research/blueprint/pack --connectors kestrel/connectors --web kestrel/web --assets kestrel/assets
                                                       # the web app at http://127.0.0.1:8790/ with live tables
```

**9-max tables.** A table connector (`codec: structured`) is played by a 9-max model at 2–9 handed tables, any bet sizes. The test platform is a PokerKit tournament against rule bots on this computer:

```
uv --project research run python kestrel/testplatform/ninemax_platform.py &       # 127.0.0.1:8793
kestreld play kestrel/connectors/testplatform.yaml --model research/models/ninemax/nm51 \
    --tournaments 20 --hands 100000 --out sessions/test9 --pack research/blueprint/pack
kestreld play kestrel/connectors/testplatform.yaml --model research/models/ninemax/nm25 --solver search \
    --search-samples 1024 --tournaments 20 --hands 100000 --out sessions/test9s --pack research/blueprint/pack
```

**Search** (`--solver search` or `search-robust`, or the Solver box of a new 9-max table) plays nm25 with search at
decision time, before the flop and in pots of up to three players after it: about 2 s a decision on 8 cores at the
default 1,024 deals (`search_samples` in the settings, 1,024 to 4,096: with 256 deals search lost 5-6.5 bb/100 to
the plain network, because its estimates of each move's value are too noisy), 3× that for `search-robust`. Without it, a 9-max table plays
the network's own policy.

Search assumes every opponent plays like the network. That holds against strong, balanced players (+4 to +6 bb/100
over the plain network against nm25-like tables) and fails against loose ones: on the test platform's calling
stations it lost -96.5 bb/100 where the plain network won +75.5. Against unknown or loose opponents use the plain
network, `search-exploit` (plays each opponent as its profile says) or `search-robust`.

**Models** (`--model`, or the Model box of a new table):

To train your own, export it and install it (in a package or as a folder), see [`docs/custom-models.md`](docs/custom-models.md).

| Model | Game | Notes |
|---|---|---|
| `nm51` | 9-max tournaments, 10-25bb, ICM | the default (2026-11-29): nm25 trained further against calling stations, bluffers, jammers and odd raise sizes; beats nm25 against each of them and is level with it head to head |
| `nm51-pro` | 9-max tournaments, 10-25bb, ICM | an option that plays a poker pro's preflop way (2026-12-06): nm51 trained on his six corrections, and Kestrel enforces them (`play_rules: pro`, below). About 0.65 bb/100 behind nm51 against human-like players; released over a failed gate, since the gate's bands check the very spots his rules change |
| `nm25-pro` | 9-max tournaments, 10-25bb, ICM | a pro model: nm25 trained on the pro's preflop corrections (2026-12-06); passed the pro family's gate (rules followed 90-99.9% by the network alone, level with nm51-pro) |
| `nm46-pro` | 9-max tournaments, 10-25bb, ICM | a pro model: nm46 trained on the pro's six corrections (2026-12-06); passed the pro family's gate, level with nm51-pro (-0.1 bb/100 [-0.7, +0.4]) |
| `nm51-pro2` | 9-max tournaments, 10-25bb, ICM | a pro model: the family's champion, nm51-pro trained with his rules on in its own games (+0.45 [+0.13, +0.76] bb/100 against nm51-pro) |
| `nm46` | 9-max tournaments, 10-25bb, ICM | an option for aggressive tables (2026-11-29): nm25 trained further against two maniacs and a stronger exploiter; about level with nm25 and nm51 head to head (−0.14 and −0.3 bb/100, neither clear of zero) |
| `nm25` | 9-max tournaments, 10-25bb, ICM | the previous default |
| `nm17` | 9-max tournaments | an earlier champion |
| `nm30` | progressive knockout (bounty) tournaments | calls wider as an opponent's bounty grows (42.9%, 44.0%, 46.0% for none, small and large) |
| `nm37` | 6-max cash, 50-250bb | **experimental**: a 30-minute exploiter still wins +5.6 bb/100 against it |

Every 9-max model keeps Kestrel's early-shove rule: it never shoves a real stack first in from the first two seats (Rules::early_shove_bb, 15bb).

**The pro models** (2026-12-06) are a second model family, built for a poker pro who wants Kestrel to play his way: each is a standard model trained on his preflop corrections and played with his rule set. nm51-pro is the first; nm51-pro2, nm51-pro trained further with his rules played in its own games, beat it (+0.45 [+0.13, +0.76] bb/100) and is the family's champion; nm25-pro and nm46-pro passed the family's gate and ship with it; nm17-pro failed it (poker-sense 3 of 9 checks, 4 needed) and is not shipped. The apps list them in their own group, and `/v1/engines` gives each model's `family` and `play_rules`.

**The pro's rule set**: a model whose `net.json` says `"play_rules": "pro"` (nm51-pro; a recipe's `play_rules: pro` puts it there) plays a poker pro's six preflop corrections on top of its network, after dropping moves under 5%: the big blind never folds heads up to one raise of at most 2.5bb; first in from UTG to the hijack, 88+ and AQ+ never fold; folded to the button, it raises to the size nearest 2bb with any two cards; a pair 55-TT with 20bb or more calls a raise of at most 3bb; the big blind with 15bb or more calls instead of moving all in; and in a raised pot two others are already in, it folds unless QQ+ or AK. Other models play the standard rules: the same 5% floor, and that fold with JJ+ or AK. nm51 trained on the pro's corrections follows them 89-99.9% of the time on its own (nm51: 9-94%). Against nm51 with the standard rules it is level against the rule bots and about 0.65 bb/100 behind against eight human-like players; either three-way fold costs about 98 bb/100 at a table of calling stations (`research/results/pro_model/`, `research/results/rules/`). The C++ rules match research's `pro_rules.py` on every decision of the self-test (`selftest_pro`).
**Mined rules** (2026-12-06): a model can also carry rules its family found in its own play (research's `rule_mine.py`
and `rule_cycle.py`): conditions on 21 facts about the decision (street, position, stack, price to call, pot, players
in, the hand and its strength) and a move to always play or never play, kept only after winning on duplicate deals on
two seeds against copies of the model, the rule bots and eight human-like styles. They ship as data in `net.json`
(`"mined_rules"`), Kestrel applies them after the rule set above, `/v1/engines` gives each model's count and an
advice's `mined_rules` how many matched the spot. The C++ matches research's `mined_rules.py` on every decision of the
self-test (`selftest_mined`, with test rules). No released model carries any yet: the first full mining round on
nm51-pro found none worth adding, although the miner finds a planted leak costing 4 bb/100.

Tournament models also follow two measured rules (2026-12-01, `core/src/play_rules.cpp`): they never play a move their network gives less than 5% (a drawn 1% fold of AQ under the gun was the noise), and before the flop they fold a raised pot two or more others are already in unless they hold JJ+ or AK. Together +0.83 bb/100 against the network alone; five other preflop rules were measured and not added (research/docs/2026-11-23-review-and-plan.md, "The pro's corrections").

**Reading over-shovers** (2026-12-01): Kestrel counts how often each player moves all in before the flop (the opponent book for bot sessions, and every seat of a practice table, for the whole table). A player whose rate reads 25% or more after at least 15 hands (shrunk towards the normal 7.5% as if seen 30 hands) has their all-in called with pre-flop equity of 0.55 or better against a random hand (0.50 from a 75% rate), and folded otherwise. Against a player who shoves every hand, nm51 takes 79 bb/100 as it is and 247 so adapted; against a top-30% shover, 9 and 28 (`research/scripts/jammer_test.py`). Below 25% the gain is small and a wrong read costs more, so Kestrel plays its own strategy. The answer is marked `shove_read` in `/v1/decide`.

**Reading calling stations** (2026-12-01): Kestrel also counts each player's bets and raises against their calls after the flop. A player whose aggression reads below 0.20 after at least 30 of those (shrunk towards 0.5 as if seen 20) is a calling station. After the flop with one still in the hand, Kestrel bets or raises its biggest size short of all in with strength of 0.60 or better, and never bets or raises below 0.50 (no bluffs: a station calls them). Against a station that plays every hand this takes 28 bb/100 more than nm51's own play; against one that plays its top 30%, 8 more (`research/scripts/station_test.py`). Misread against a normal player it changes the result by −0.4 bb/100 [−1.1, +0.3], within noise. Normal players read 0.55 to 0.71. The answer is marked `station_read` in `/v1/decide`; a spot sent to `/v1/decide` can carry `"aggression": {player: value}`.

**Reading over-bluffers** (2026-12-02): Kestrel counts how often each player bets when no one has bet yet after the flop. A player whose rate reads 0.48 or more after at least 30 chances (shrunk towards 0.37, the median real player, as if seen 20) is read as an over-bluffer: facing their bet or raise after the flop, Kestrel calls instead of folding with strength 0.50 or more. On 660,000 real hands (HandHQ) such players lost 42% of their called river bets later on, against 35% for everyone and 31% for the most passive (`research/scripts/bluff_read.py`); against rule bluffers the call-down takes 11 to 24 bb/100 more than nm51's own play and costs 0.2 to 0.6 when the player is not one (`research/scripts/bluffer_test.py`). nm51 itself bets first 53% of the time, so on practice tables the read also fires against network seats; that costs −0.2 bb/100 [−0.9, +0.5]. The answer is marked `bluffer_read` in `/v1/decide`; a spot can carry `"open_bet": {player: value}`.

**Multi-table tournaments** (2026-12-02). A tournament connector can also say how many players are left in the whole tournament and their stacks (`players_left`, `field_stacks` or `average_stack`), with `payouts` as the whole tournament's ladder. Kestrel then takes ICM over the field rather than over its own table: it works out what each finishing place at its table is worth in the whole tournament and plays the table with those payouts (`field_icm` in `core/src/icm.cpp`; at the final table that is the ladder itself). `kestrel_field_icm_check` checks it against drawing the whole field's finishing order, and checks that the table's view stays within 1-5% of the spread of equities over the field (a 45-player field two tables from the final, the bubble, 900 left with 135 paid), at under 80 ms a table, once a hand. The test platform has a multi-table mode (5 tables of 9 by default, tables broken and balanced as players bust):

```
uv --project research run python kestrel/testplatform/mtt_platform.py --tables 5 --paid 9 &      # 127.0.0.1:8794
kestreld play kestrel/connectors/testplatform-mtt.yaml --model research/models/ninemax/nm51 \
    --tournaments 20 --hands 100000 --out sessions/mtt --pack research/blueprint/pack
```

The same tournaments over a WebSocket, with no polling (2026-12-05): the platform pushes Kestrel's next turn, or the end of its tournament, after every move.

```
uv run --with websockets==14.1 --project research python kestrel/testplatform/mtt_ws_platform.py --key test &   # 127.0.0.1:8799
KESTREL_TESTWS_KEY=test kestreld play kestrel/connectors/testplatform-mtt-ws.yaml --model research/models/ninemax/nm51 \
    --tournaments 20 --hands 100000 --out sessions/mtt-ws --pack research/blueprint/pack
```

Each decision in the session log records `field_players`, the field it was played over. Without the field's fields, or with `game: {field_icm: off}` in the connector, a tournament is played as a single table, as before. Measured against that on the test platform with nm51, field ICM was not better: −0.016 [−0.031, −0.000] of the prize pool a tournament with 45 players paying 9, +0.011 [−0.007, +0.028] with 90 paying 14. It cashes less often and finishes high more often (it plays for chips, where the single-table view plays every table as a final table), which against these rule bots evens out. Against a field of nm51 networks it did worse, −0.0068 [−0.0157, +0.0021] (`docs/design.md`, Connector files).

Other connectors: `pokerpi.yaml` (a self-hosted bot tournament server, long polling), `testplatform-ws.yaml` (the test platform over a WebSocket, speaking Open Poker's protocol: `uv run --with websockets==14.1 python kestrel/testplatform/ws_platform.py`) and `openpoker.yaml` (a draft until the account exists). The connector format is in [`docs/design.md`](docs/design.md#connector-files).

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

The web app shows every running table live, each on its own screen. Switch screens with tabs or keys `1`–`9`, press `g` for a grid of all tables, `n` to start a new table and `t` to change theme. Each screen shows:
- the cards, the pot and the betting as it happens;
- Kestrel's decision, with its probabilities;
- the session's results.

## The database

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
([design](docs/design.md#embeddings-and-similarity-2026-11-16)).
The database uses write-ahead logging, so it can be read (sqlite3, a notebook) while Kestrel plays. SQLite is built
into Kestrel, so there is nothing to install.

**Collusion:** `GET /v1/collusion?connector=C` (or `kestreld db collusion C`) looks for soft play between pairs of the other players at Kestrel's tables, from the whole-table records: fewer bets into a partner and more folds to a partner's bets than both players' own styles predict, in both directions, Holm-corrected. See [`docs/design.md`](docs/design.md#collusion-2026-11-29).


`Kestrel` (built beside `kestreld` when Qt 6 is installed: `qt6-base-dev` on Debian) shows the same tables as the web app, drawn live, with a grid of all of them and your moves at a practice seat. It installs models, checks and adds connectors, and is the admin for Kestrel's settings: ports, LAN access and its token, the default model, 9-max search deals per decision, TexasSolver and folders, saved to `settings.json` and applied by restarting the server. It starts Kestrel itself when it isn't running. `Kestrel --tab settings` opens on a tab.

## Docker (the lab)

`kestrel/Dockerfile` builds the server with nm51, nm51-pro, nm51-pro2, nm46-pro, nm25-pro, nm46, nm25, nm17, nm30 and nm37 and the web app; CI (`kestrel-docker.yml`)
self-tests every image (nm17, nm30's bounties, nm37's cash) and pushes it to `ghcr.io/nodalytics/kestrel`.
`kestrel/docker/compose.yml` runs it beside the test platform for unattended bot sessions:

```
sh kestrel/docker/deploy.sh            # the image CI pushed (main), after a one-time docker login ghcr.io
sh kestrel/docker/deploy.sh --local    # or build it on this machine
```

It listens on the host's `127.0.0.1:8890` only (the inside port is the same: the server checks the Host header,
port included). Everything it keeps is in the `kestrel-data` volume: `kestrel.db`, sessions and the access token.
Every visitor needs the token, since requests reach the container from the Docker network, not from its own
loopback. A domain in front of it (a tunnel or proxy) needs `--public-host NAME`: that name is served with the token
only, and writes only from `https://NAME`. A new image ends the bot sessions in play; start them again.

On the web at **https://kestrel.stbfarm.org**: the lab's nginx proxies it to the container
(`kestrel/docker/nginx/kestrel.stbfarm.org.conf`, installed once with `sudo sh kestrel/docker/install-nginx.sh`),
like poker.stbfarm.org. Only Cloudflare's addresses reach the site, the shutdown endpoint is refused there, and
Kestrel serves the name (`KESTREL_PUBLIC_HOSTS` in compose.yml) only with its access token: open
`https://kestrel.stbfarm.org/?token=...` once per device (the token: `docker exec kestrel-kestrel-1 cat
/data/config/kestrel/token` on the lab). Put Cloudflare Access in front as well.

## Build and self-test

```
cmake -S kestrel -B kestrel/build && cmake --build kestrel/build -j
kestrel/build/kestrel_selftest --vectors kestrel/testdata --model research/models/ninemax/nm17 \
    --pack research/blueprint/pack          # or: ctest --test-dir kestrel/build
```

The self-test replays reference data written by the Python code in `research/scripts/`: `advisor_vectors.py` for 9-max, and `kestrel_hu_vectors.py` for 1,160 logged Slumbot decisions. For each decision it checks:
- the actor and the street;
- the legal actions and the raise sizes;
- the features and the network's output.

It also checks the payoffs and ICM, and for heads-up the blueprint's node, bucket, strategy and raise sizes. For platform tables it re-describes 1,922 self-played decisions as a platform would and must get the network's own answer exactly. It prints `PASS` only if all of them match.

`ctest` also replays nm30's vectors (bounties) and nm37's (6-max cash, deep stacks, three empty seats).

The data it reads (the network `models/ninemax/nm17/net.bin` and the heads-up pack `blueprint/pack/`) defaults to `../research`. Set `-DKESTREL_DATA=...` to point elsewhere.

| Path | Contents |
|---|---|
| `core/` | game state (port of `ninemax_engine.Tables`), ICM, network features and forward pass, heads-up blueprint and buckets |
| `connectors/` | connector files, the codecs (`acpc` heads-up, `structured` tables), the session runners, the server and the JSON-RPC gateway |
| `testplatform/` | PokerKit tournament platforms for testing table connectors: one 9-max table (`ninemax_platform.py`), several tables with the field reported (`mtt_platform.py`, and over a WebSocket `mtt_ws_platform.py`), and the WebSocket one (`ws_platform.py`) |
| `docs/design.md` | the design |
| `assets/` | the logo: `logo.svg` (app icon), `logo-mark.svg` (the bird), `logo-animated.svg` (hovering, for busy states) |
| `connectors/*.yaml` | connector files; `slumbot.yaml` is the worked example |
| `tools/selftest.cpp` | the self-test |
| `testdata/` | reference vectors from `scripts/advisor_vectors.py` |
