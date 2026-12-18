# Porting Kestrel to Rust

This file tracks the port, and stays here as its record. It lives beside the C++ Kestrel's archived pipeline
(`workflows/`), where the C++ itself moves when the port is done. Paths name the C++ from `kestrel/` (`core/src/...`)
and the Rust from `kestrel/rust/` (`src/...`).

The goal is a Rust Kestrel that does everything the C++ one does. The C++ keeps shipping until the Rust matches it.
Each part is checked against the C++ before it counts as ported:

- **Numbers** must be bit-identical to the C++ on Linux, or within the self-test's tolerances where the C++ itself
  is not deterministic.
- **Behaviour** must match the C++ checks: `ctest`, `tools/server_check.sh` and the connector platforms.

The order: the core, then the connectors, then the programs, then the tests, then deployment.

The layout follows the C++. Each C++ folder is a module folder of the same name, and each C++ file is a module of the
same name inside it:

| C++ | Rust |
| --- | --- |
| `core/src/table.cpp` | `src/core/table.rs` |
| `connectors/src/server.cpp` | `src/connectors/server.rs` |
| `tools/selftest.cpp` | `src/bin/kestrel_selftest.rs` (a program is a binary, named as the C++ one) |

## 1. The core (`core/`)

| C++ | Rust | Status |
| --- | --- | --- |
| `table.cpp`: the hand, legal moves, menus, payoffs | `src/core/table.rs` | ported |
| `icm.cpp`: Malmuth-Harville, Malmuth-Weitzman, end stacks | `src/core/icm.rs` | ported |
| `icm.cpp`: `field_icm` (sampled) | `src/core/icm.rs`, `src/core/random.rs` | ported: the random numbers are made as libstdc++ makes them, so it matches the Linux C++ exactly |
| `net.cpp`: features, strength, net.bin, the MLP forward pass, policy, start/end equity | `src/core/net.rs` | ported |
| `net.cpp`: the sets and attn architectures, the size head | | to do. No shipped model uses them, and there are no vectors to check them against yet. |
| `net.cpp`: `embed_hidden`, `cosine` | `src/core/net.rs` | ported |
| `net.cpp`: `forward_batch` | `src/core/net.rs` | ported: its sums in the order GCC's OpenMP SIMD reductions take them (four partial sums), so it matches the Linux C++ exactly |
| `play_rules.cpp`: purify, the three-way fold, the pro's set, the reads, mined rules | `src/core/play_rules.rs` | ported |
| `ninemax_spot.cpp`: a platform's spot to a table (`NMSpot`, `ninemax_decide`) | `src/core/ninemax_spot.rs` | ported |
| `ninemax_search.cpp`: search | `src/core/ninemax_search.rs` | ported: std::shuffle and the distributions as libstdc++ makes them |
| `buckets.cpp`: card buckets | `src/core/buckets.rs` | ported |
| the C libraries: PokerHandEvaluator (seven-card ranks), hand-isomorphism (hand indices) | `src/cards/` | ported: Kestrel's own, numbered as the C libraries number |
| `headsup.cpp`: the heads-up blueprint, off-tree mapping, defence floor | `src/core/headsup.rs` | ported |
| `resolve.cpp`: the river re-solve | `src/core/resolve.rs` | ported: on threads at the root as the C++, its tied ranks in libstdc++'s sort order (`std_sort`); the river buckets rank each holding once per board, so it is faster than the C++ |
| `texassolver.cpp`: TexasSolver as a separate program | `src/core/texassolver.rs` | ported |
| `luck.cpp`: luck-adjusted heads-up results | `src/core/luck.rs` | ported |
| `models.cpp`: SHA-256, verifying, listing and installing models | `src/core/models.rs` | ported |
| `practice.cpp`: practice tournaments | `src/core/practice.rs` | ported: moves drawn as libstdc++'s `discrete_distribution` draws them |

**How it is checked:**

- The cards: `cards_check` and `kestrel_cards_dump` print hashes over every seven-card hand's rank, every preflop, flop
  and turn hand's index, 20 million random river hands and the data pack's buckets on random hands; the two outputs
  must be identical.
- The spots: `kestrel_spot_dump --make` writes 3,000 random platform spots (2-9 players, chips at several scales, antes,
  chip and prize tournaments, multi-table fields, knockouts, reads, off-menu sizes, broken spots). The C++ and the Rust
  decide each with six models, 200 of them with search in several settings, and `tools/compare_json.py` compares the
  advice, every number at tolerance 0.
- Heads-up: `kestrel_hu_dump --make` writes random ACPC hands with their settings (salted or deterministic off-tree
  mappings, rounding, purification, the defence floor, river re-solves with and without it), and `hu_dump` decides
  them as the C++ does. With `--texassolver BIN --resources DIR` some go to TexasSolver (one thread, so it repeats).
- Luck, models and practice: `kestrel_luck_dump` and `luck_check` on random log lines, some malformed;
  `tools/models_fixtures.py` builds model folders and packages, good and bad, for `kestrel_models_dump` and
  `models_check`; `kestrel_practice_dump` and `practice_check` play five tournaments (one model, a human seat, a
  lineup, knockouts, heads-up) and record every event. Each pair must give the same record, strings included.

- `cargo build --release`, then `core_check --vectors kestrel/testdata/vectors_nm51.json --model research/models/ninemax/nm51`.
  This replays research's vectors with the C++ self-test's tolerances.
- `--dump rust.json`, beside `kestrel_core_dump ... --dump cpp.json`, then
  `tools/compare_core_dumps.py cpp.json rust.json --tol 0`.
  This checks that every value matches the C++ bit for bit.
- `--bench N` on both times the forward pass.
- CI runs all of this for every shipped model (`.github/workflows/kestrel.yml`).

## 2. The connectors (`connectors/`)

Ported:

- the ACPC codec (`codec_acpc.cpp`, `src/connectors/codec_acpc.rs`), which luck reads hands with;
- the records, which need no network (in CMake they are now their own library, `kestrel_records`, so they build
  core-only):
  - the database (`store.cpp`, `store.rs`), on SQLite built in through `rusqlite`, with the same schema, so either
    side reads the other's `kestrel.db`;
  - the opponent book (`opponents.cpp`, `opponents.rs`) and profiles (`profile.cpp`, `profile.rs`);
  - the collusion read (`behaviour.cpp`, `behaviour.rs`).

How they are checked: `tools/connectors_fixtures.py` makes table records (players with styles, a colluding pair,
shown cards, a few malformed records). `kestrel_connectors_dump` and `connectors_check` play them through the book,
the profiles, the collusion read and the database. `tools/compare_connectors.py` then compares the dumps, every
database row and the saved book.

- 6,000 hands: 117,215 numbers and 14,677 database rows identical. The planted pair is the only one flagged. C++
  0.97 s, Rust 0.67 s at 3,000 hands.
- One difference in the text, not the values: nlohmann writes an exponent with two digits (`e-07`), serde_json
  with one (`e-7`). Every reader parses the files, so it is left.

- connector files (`connector.cpp`, `connector.rs`): loading and checking a file, the folder, installing and
  removing one, and `render`. The YAML reader (`yaml.rs`) is yaml-rust2's event parser with yaml-cpp's rules for
  scalars, numbers through the C library's strtoll and strtod as the C++ reads them.
  - Checked on the shipped files and 319 others (`tools/connector_cases.py`): mutations that break each check, odd
    scalars, JSON forms. Every spec, error, render and install step is identical
    (`tools/compare_connector_files.py`), except the wording of the 3 syntax errors: each parser rejects the same
    files in its own words.

- the transports (`connector.rs`: HTTP through ureq, a WebSocket through tungstenite, the patient wrapper) and
  sessions (`session.cpp`, `session.rs`).
  - Checked end to end by `tools/compare_sessions.sh`. Each case plays a freshly started, seeded test platform once
    with the C++ `kestreld play` and once with the Rust. `tools/compare_sessions.py` then compares hands.jsonl,
    summary.json, opponents.json, refused.jsonl, replay_errors.jsonl and every database row.
  - The cases: the 9-max, multi-table and both WebSocket platforms; heads-up on `tools/acpc_platform.py` (a seeded
    server with Slumbot's API), with and without the river re-solve; and the refusal paths (fallbacks, errors, the
    errors-in-a-row stop) through `tools/refusing_platform.py`. All identical.
  - Heads-up needs `--salt`: the engine maps an off-tree bet with a draw salted from the OS, so two C++ runs
    differ without it. `kestreld play --salt` is new, for reproducing a session.
  - The WebSocket worker sleeps in `poll()` on the socket and a wake-up channel that `send` writes a byte to. It reads
    non-blocking, and the socket has `TCP_NODELAY`. A move goes out the moment it is queued: on the lab's echo test the
    round trip fell from a median of 6.9 ms (the earlier 5 ms read-timeout loop) to 21 µs. The four WebSocket session
    cases are still identical, and now as fast as the C++ or faster. Without `poll()` (not Unix) it falls back to 1 ms
    sleeps.
  - Not covered: outages (the patient wrapper's waits) and TLS, which the test platforms don't serve.

- the server and its REST API (`server.rs`), and the gateway: WebSocket, TCP and MCP (`gateway.rs`), with
  the C++ and Rust `kestreld serve` and `kestreld mcp` compared.
  - HTTP is our own small HTTP/1.1 server and client (`http.rs`), following cpp-httplib 0.18.3:
    - its routing order (security check, files, routes, an empty 404);
    - path and query decoding;
    - the static files' rules (a folder without its slash redirects, no escape above the root);
    - keep-alive (5 requests, 5 s).

    `tiny_http` was ruled out because its chunked writer holds 8 KB before sending, which would delay the live
    events.
  - Checked by `tools/compare_servers.py`. Each side is started in the same scratch folder, with the same token and
    seeded platforms, and answers 267 requests:
    - every route, with malformed input;
    - the host, origin and token checks, from this computer, from the network and through a public name;
    - the static files;
    - sessions on two platforms, and practice tables (watched, a match, a human seat);
    - the event stream;
    - the WebSocket and TCP gateways, and MCP;
    - the start-up lines, "already running", and stopping a table and the server;
    - request bodies (past the limit, chunked, malformed);
    - pruning past 50 ended tables.

    All identical but two:
    - the wording of a YAML syntax error;
    - a chunked body past the limit: the Rust refuses it (413), while httplib caps only Content-Length bodies and
      waits for the chunk.
  - Includes main's server changes (PR #38): a refused session leaves no table, and only the newest 50 ended tables
    stay listed.
  - Fixed in both, after a security review of the port:
    - request bodies are capped at 16 MB (413), and read only after the host, origin and token checks, as httplib
      reads them. The Rust had allocated the stated Content-Length up front, before any check.
    - `/v1/decide` refuses a heads-up solver the server lacks. Each new name had cached another engine, a copy of the
      pack.
  - Fixed in both, found by the comparison: a JSON-RPC request whose `method` is not a string ended the C++ server
    over WebSocket and `kestreld mcp`. `value("method", "")` threw outside any try. Both now answer "invalid
    request".
  - The 9-max spot parser (`NMSpot::from_json`) now reads as nlohmann does, with its errors. `json_util` moved to
    `core` for it.
  - `kestreld serve --salt` is new, for reproducing heads-up advice, as `play --salt` is for sessions.
  - Heads-up engines are shared between tables behind a lock, one decision at a time, as the C++ shares them.

## 3. The programs (`tools/`, `app/`)

- `kestreld` (`src/bin/kestreld.rs`): every subcommand, option, output line and exit status as the C++'s.
  - Checked by `tools/compare_kestreld.py`: 94 cases. Each binary runs in turn from the same release layout (bin/
    beside share/kestrel), with the same home folders. The cases:
    - `list`, `check` on every shipped connector and broken ones;
    - `connectors` list/add/replace/remove, and their refusals;
    - `models` list, verify and install on models_fixtures.py's library and packages;
    - `luck` and `db` (stats, sessions, import, collusion) on the session cases' folders;
    - `play`'s and `serve`'s refusals;
    - `start` and the double-click (settings.json, no web app, a taken port).

    All identical but 5 that differ only in a library's wording (YAML syntax, a missing folder, a JSON parse error).
  - Fixed in the C++, found by it:
    - an exception no command caught (a malformed settings.json, an option that is not a number, a bad line in a
      session log) ended in std::terminate; `main` now reports it as `kestreld: <reason>`, exit 1, as the Rust does.
    - the "already running" check (and `mcp`'s) waited httplib's default 300 s for an answer, so a port held by another
      program hung start-up for five minutes; it now waits 5 s, as the Rust does.

To do:

- the self-test and the check tools: `kestrel_selftest`, `kestrel_resolve_check`, `kestrel_hu_check`,
  `kestrel_play_rules_check`, `kestrel_field_icm_check`, `kestrel_search_check`, `kestrel_search_match` and
  `kestrel_behaviour_check` are ported (`src/bin/`), with the libstdc++ pieces they draw from (`Mt32`, the 32-bit
  mt19937, and `lognormal`, in `random.rs`; `cfmt`, the C library's printf for `%e` and `%g`). Their comparison,
  `tools/compare_checks.py`, runs every ctest case and search_match on both and compares the output line for line
  with the timings masked: 22 cases, all identical, the self-tests' worst errors included. The Rust self-tests take
  8-16 s against the C++'s 20-117 s.
  - Found by it: `kestrel_resolve_check` fails in the C++ as in the Rust, on the same decisions. With
    `--run blueprint/pack` 77 of 121 decisions differ from `vectors_headsup_resolve.json`; with the run the vectors
    name (`--run blueprint/run2 --abs blueprint/pack`) 50 of 121, by up to 0.45. The vectors or the check's set-up
    are stale; to settle before the release checklist relies on it again;
- the desktop app: `app/` (its own crate in the workspace, `kestrel-poker-app`; the program is `kestrel-app`), with egui (eframe) in place of Qt, screen
  by screen as `kestrel/app/`: the header, Tables (list, drawn table, hand log, decision bars, the grid, your move at a
  practice seat, new table and practice dialogs), Review, Spot study, Trainer, Opponents, Models, Connectors, Settings
  and Log, the same keys (1-9, g, n, t) and both themes. It talks to `kestreld` over the same REST routes and event
  stream, and starts `kestreld start` when none runs. Checked by running it in Xvfb against the Rust `kestreld` on a
  private port with a practice table, and capturing every tab: live tables, a spot asked, a trainer move answered and
  a session log reviewed all drew. egui's fonts have no card-suit or icon symbols, so the suits, the status dot, the
  theme button and the message-box badges are painted.

## 4. The tests

To do: ctest's self-tests and checks, and `server_check.sh`.

The programs in `src/bin/` other than `kestreld` are there to prove the port: the dump tools (`core_check`,
`cards_check`, `spot_check`, `hu_dump`, `luck_check`, `models_check`, `practice_check`, `connector_check`,
`connectors_check`) answer the C++ `kestrel_*_dump` tools, and the check tools answer the C++ checks. Once a tool's
output matches the C++, it moves to `research/` with the C++ (the folder move), and `cargo test`, the native Rust
tests, are Kestrel's own tests. What the release checklist runs today (`kestrel_selftest`, `kestrel_resolve_check`)
then needs a `cargo test` that reads the same vectors and models.

The test platforms (`testplatform/*.py`) and the Python comparison tools stay in Python: they referee the C++ and
the Rust, so they share no code with either, and the platforms run the game through pokerkit, an independent rules
engine. With the folder move they go to `research/` (with the connector files' comments, `compare_sessions.sh` and
CI updated in the same commit), so `kestrel/` holds only the Rust.

## 5. Deployment

The release pipeline is the Rust's; the C++ one's three workflows are kept, as they last ran, in `workflows/` here
(GitHub runs only `.github/workflows/`).

- `kestrel.yml`: the `compare` job (every comparison above); `package` on Linux, macOS and Windows on every change
  (kestreld, the egui desktop app and kestrel_selftest, built `--locked`; the library's tests; four self-tests against
  research's vectors; then `packaging/package.sh`, the C++ install's layout: `bin/` beside `share/kestrel/` with the
  web app, assets, testdata, the ten networks, the heads-up pack and the crates' licences); on a tag, `release`
  (GitHub release with SHA256SUMS) and `crates` (`cargo publish --workspace` with the `CARGO_REGISTRY_TOKEN` secret).
- the crates: `kestrel-poker` (the library, imported as `kestrel`, and kestreld; `kestrel` on crates.io is another
  project's) and `kestrel-poker-app` (the desktop app). Their version is the server's (0.5.8).
- `kestrel-release.yml`: checks the version against `server.rs` and both `Cargo.toml`s, tags, starts `kestrel.yml`
  and `kestrel-docker.yml`.
- `kestrel-docker.yml`: builds `kestrel/rust/Dockerfile` (no libssl or libgomp in the image: rustls, a bundled
  SQLite), self-tests it and pushes `ghcr.io/nodalytics/kestrel`; on a pull request it builds and tests only.

Checked on the lab: the Linux package, unpacked, passes its self-test against its own testdata and its `kestreld start`
serves every network, the pack and the web app from beside itself; the image (259 MB) passes the self-tests the
workflow runs (nm17, nm37, the mined rules) and its server answers; `cargo publish --workspace --dry-run` packages
both crates (211 KB and 75 KB) and builds them from the packaged sources. macOS and Windows are first built by CI.

To do:

- the lab deploy (`kestrel/docker/compose.yml`, `deploy.sh`): once this is on `main`, `kestrel-docker.yml` pushes the
  Rust image as `:main`, and a deploy runs it;
- a macOS app bundle for the desktop app (the C++ shipped `Kestrel.app`; the Rust ships the bare `kestrel-app`).
