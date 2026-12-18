# Open items

As of 2026-12-17. Kestrel 0.5.8 is released and running on the lab, and no pull requests are open.
Nothing is half-done: each item below is waiting on a decision or a new idea.

## Decisions

### 1. The three-way fold: drop it or gate it

- **The rule:** in a raised pot before the flop that two or more others are already in, fold unless the hand is a
  premium.
  - Standard models play `fold_3way`, where a premium is JJ+ or AK.
  - Pro models play `fold_3way_pro`, where a premium is the pro's QQ+ or AK.
  - Code: `kestrel/core/src/play_rules.cpp` and `research/scripts/pro_rules.py`.
- **For keeping it:** in the overlay test on nm51 the rule was worth +0.26 bb/100.
- **Against it:** either version costs about 98 bb/100 at a table of calling stations (`research/results/rules/`;
  `kestrel/README.md`, "The pro's rule set").
- **The options:**
  - drop the rule;
  - or gate it, so that it doesn't apply when the table reads as calling stations. Kestrel has had a calling-station
    read since 0.5.5.
- **Either way:** change the rule and its entry in `kestrel/README.md` in the same commit, and replicate the evidence
  first (`.claude/skills/model-judging`).

### 2. The field-ICM default in multi-table tournaments

- **Now:** field ICM is on whenever a connector sends the field (`players_left`, plus `field_stacks` or
  `average_stack`). `game: {field_icm: off}` turns it off (`kestrel/connectors/src/session.cpp`).
- **Measured** with nm51 on the test platform, as a share of the prize pool, against the single-table view:

  | Field | Field ICM |
  | --- | --- |
  | 45 players, 9 paid, rule bots | −0.016 [−0.031, −0.000] |
  | 90 players, 14 paid, rule bots | +0.011 [−0.007, +0.028] |
  | a field of nm51 networks | −0.0068 [−0.0157, +0.0021] |

  It cashes less often and finishes high more often (`kestrel/docs/design.md`, Connector files).
- **The question:** should it be off by default, so a connector has to turn it on, or stay on?

### 3. A Rust port of Kestrel

- **The size:**
  - About 14,000 lines of C++, including the Qt desktop app.
  - Its dependencies would each need a Rust replacement or a wrapper: PokerHandEvaluator and hand-isomorphism
    (which must match their C++ results exactly), cpp-httplib, IXWebSocket, yaml-cpp and SQLite.
  - Qt's Rust bindings are weak, so the app would likely move to Tauri, or only the web app would be kept.
  - The release workflows for Linux, macOS and Windows would need rebuilding.
- **Speed:** about the same as C++ after tuning. The hot path is the network's matrix maths (`kestrel/core/src/net.cpp`:
  OpenMP simd reductions, an AVX2 kernel picked at run time).
  - Rust never reorders floating-point sums on its own, so those loops need explicit vector code: `std::arch`, `pulp`
    or `wide`, with rayon for the threads.
  - A different summation order moves the last bits of every output, so the self-test tolerances against research's
    vectors need re-checking.
- **What it would prevent:** of the issues a review found on 2026-12-17, only one.

  | Issue | Prevented by Rust? |
  | --- | --- |
  | Detached WebSocket and TCP threads keep a reference to `hub.quit`, a local in `serve()` (`connectors/src/gateway.cpp`), and can read it after it is freed | Yes |
  | A failed `POST /v1/sessions` leaves a table stuck at "starting" (`connectors/src/server.cpp:590-611`) | No |
  | Finished tables are never removed from `hub.tables` | No |
  | `docs/design.md` describes a WebSocket at `/v1/ws` with events that don't exist | No |
  | The access-token file gets no permission restriction on Windows | No |

  - Typed request parsing (serde) would also make crashes on bad input less likely.
  - Rust's random-number crates give the same results on every platform. C++'s standard library doesn't guarantee
    that, which is why macOS and Linux dealt different replay hands.
- **Recommended instead, first:**
  1. Fix the four C++ issues above that Rust wouldn't prevent automatically: the orphaned table, the tables never
     removed, the thread lifetime and the WebSocket docs.
  2. Add a CI job built with AddressSanitizer, UndefinedBehaviorSanitizer and ThreadSanitizer that runs ctest and
     `tools/server_check.sh`. It catches the class of bug Rust would prevent.
- **If Rust is still wanted:**
  - Port only the server and connector layer (`kestrel/connectors/`), where these bugs live, and keep the C++ core
    behind a foreign-function interface (the `cxx` crate).
  - Start with a time-boxed trial to measure the effort and the build complexity.
  - Rust builds go on the lab: the local toolchain can't run clippy.
- **The question:** port, partly port, or stay in C++ and add the sanitizer CI job?

## Rust Kestrel: optional features

- **Other hand evaluators, as options.** The Rust Kestrel has its own seven-card evaluator (`kestrel/rust/src/cards/`),
  numbered as PokerHandEvaluator numbers its ranks. Add crates.io evaluators, such as `poker` (Cactus Kev's method)
  and `aya_poker`, as optional Cargo features that can stand in for it.
  - Any correct evaluator works, because Kestrel only compares ranks.
  - Each option must agree with ours on every seven-card hand.
  - Pick the default by measured speed: search and the river buckets call the evaluator the most.
  - We could also write a faster evaluator of our own, with a perfect-hash table like PokerHandEvaluator's, checked the
    same way.

- **A better random number generator.** For the port, `kestrel/rust/src/core/random.rs` copies the C++ standard
  library's generators (mt19937_64 and libstdc++'s distributions), so field ICM matches the C++ exactly. Once the C++ is
  retired, replace them:
  - a cryptographically secure generator (CSPRNG), such as ChaCha20 (`rand_chacha`), for everything sampled: field ICM,
    search's deals and practice tables. It can still be seeded, so results stay reproducible where they need to be.
  - quantum or hardware entropy (a QRNG device or service, or the OS's hardware source) to seed it, or to deal practice
    tables directly where unpredictability matters more than reproducibility.
  - Check each change the way the port is checked: field ICM's values against the old generator's, within the sampling
    error.

- **A desktop app with Tauri.** The C++ Kestrel has a Qt desktop app (`kestrel/app/`); the Rust port drops it for
  now: the web app, which `kestreld` opens in the browser on a double-click, is enough. Later, a Tauri window around
  the same web app:
  - a native window and tray icon, with `kestreld` run in-process (Tauri is Rust) instead of as a child;
  - installers for Linux, macOS and Windows from the release workflow;
  - no second UI to keep in step: the window shows the web app as the browser does.

- **Kestrels that talk to each other (peer to peer).** Today each Kestrel serves its own clients (the web app,
  scripts, MCP), but no Kestrel knows about another. Model the network on Bitcoin mining: peers with no central server,
  sharing work that is cheap to check.
  - **Work units, like mining jobs:** a peer hands out small, self-contained jobs:
    - CFR iterations on a subgame or a re-solve;
    - self-play or practice hands for training data;
    - a slice of a rule-mining search or a model gate.

    Each job carries its seed and inputs, so its result is reproducible.
  - **Solver requests across peers:** a decision's solving can be spread out too.
    - 9-max search: its 1024-4096 deals are independent, so each peer takes a share of the deals and the results are
      averaged.
    - Heavy re-solves (kestrel-river, TexasSolver): each runs on whichever peer is free, the lab's 64 cores included.
    - A shared cache of solved spots, keyed by a hash of the spot, so no peer solves the same spot twice.

    A live decision has a deadline: when a peer is late, its share is dropped and the decision is made from the shares
    that arrived. That deadline is why the protocol must be fast.
  - **Results checked cheaply, like a block's proof of work:** a result is accepted only after a check far cheaper than
    the job:
    - a seed's replay of a sampled part;
    - an exploitability bound;
    - a hash of the outputs that several peers agree on.

    A peer whose results fail is dropped.
  - **Shares, like a mining pool's:** count each peer's accepted work, to schedule fairly and to see who contributes.
  - **Gossip, like Bitcoin's network:** peers announce new jobs, results, models and opponent statistics to their
    neighbours, which pass them on. A new peer joins from any one address it knows (or finds them on the local network)
    and catches up from its neighbours.
  - **Our own socket protocol, not REST:** a custom binary protocol on raw TCP sockets, as Bitcoin's own is:
    persistent connections carrying length-prefixed messages (a magic number, a message type, a length and a
    checksum, then the payload):
    - a version handshake;
    - `inv`/`getdata`-style announcements, so a peer fetches only what it lacks;
    - compact encodings (`postcard` or `bincode`), with float arrays sent raw.

    Written on `std::net`, as the WebSocket and TCP gateways are, so no framework. QUIC (`quinn`) is the alternative
    if one stream per connection proves too slow: many streams on one connection, with no head-of-line blocking.
    Two other candidates, to measure against it:
    - **WebSockets with binary frames:** framing and keep-alives come with it. It passes proxies and tunnels and
      reaches a browser. `tungstenite` is already a dependency.
    - **FIX's session layer:** sequence numbers on every message, heartbeats, and resend requests after a gap. A peer
      that drops and reconnects then recovers exactly what it missed. The payload is in FIX's binary encoding (SBE) or
      ours.

    Choose by measured latency and throughput on the lab.
  - **REST stays for clients:** the web app, scripts and MCP keep the REST API; peers use only the peer protocol, and
    authenticate with a key pair each, not the access token.
  - Rust only, after the port: the C++ has nothing to match it against.

## Notes, no decision needed

- **Connector edits through the public host are already on in Docker.** The image starts Kestrel with
  `--connector-edits token` (`kestrel/Dockerfile`, since 0.5.7), so on the lab any device with the access token can
  add or remove connectors. A bare `kestreld serve` still allows it only from its own computer.
- **The lab GPU is idle.** The pro rule cycle settled on nm51-pro2, the pro family's champion
  (`research/results/rules/cycle_pro2.json`). Training again needs a new recipe or idea.
- **nm17-pro is not shipped:** it passed 3 of 9 poker-sense checks, and 4 are needed
  (`research/results/models/nm17pro_gate.json`). It stays in `research/blueprint/`.
