<p align="center"><img src="assets/logo.svg" width="112" alt="Kestrel"></p>

# Kestrel

Kestrel is a poker advisor and self-playing bot, in Rust. It covers 9-max tournaments, with heads-up as a second
mode. It plays by itself on platforms that offer a bot API, through connectors described in a file, and serves
REST, WebSocket, TCP and MCP on `127.0.0.1`, with a web page and a desktop app on top. Kestrels can also share what
they learn with each other ([gossip](docs/gossip.md)).

Kestrel's advice is for study and its own bot tables. It has no connector for real-money sites, and it is not for
real-time assistance there.

## Start it

Double-click `kestreld` (`kestreld.exe` on Windows) in the release's `bin/` folder, or run it with no arguments: it
starts the app and opens it in your browser. On Linux, `share/kestrel/install-desktop.sh` adds it to the applications
menu.

It finds its web app, logo and connectors next to itself, and your own connectors and models in `~/.config/connectors` and `~/.local/share/kestrel/models`. The heads-up data pack goes in `~/.local/share/kestrel/pack`, or set `KESTREL_PACK`.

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

## Quick start

```
kestreld check connectors/slumbot.yaml        # what a connector talks to and the KESTREL_* variables it reads
kestreld play connectors/slumbot.yaml --hands 1000 --out sessions/slumbot --pack pack
kestreld serve --pack pack --connectors connectors   # the web app at http://127.0.0.1:8790/
```

## Documentation

| Page | What it covers |
|---|---|
| [docs/play.md](docs/play.md) | connectors, 9-max tables, search, multi-table tournaments, advice for one spot, the apps |
| [docs/models.md](docs/models.md) | the shipped models, the pro family, play rules, mined rules, opponent reads |
| [docs/custom-models.md](docs/custom-models.md) | training and installing your own model |
| [docs/database.md](docs/database.md) | the SQLite database, similar spots, opponent profiles, collusion checks |
| [docs/gossip.md](docs/gossip.md) | Kestrels sharing profiles, models, results and ideas |
| [docs/deploy.md](docs/deploy.md) | the Docker image and the lab deployment |
| [docs/build.md](docs/build.md) | building, the self-tests, the source layout |
| [docs/design.md](docs/design.md) | the design, its boundary and the connector format |

The research that feeds Kestrel (training, the Python reference) is in the private kestrel-research repository.
