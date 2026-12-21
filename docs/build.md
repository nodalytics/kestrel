# Building and testing

Kestrel is Rust: a workspace of two crates, `kestrel/` (`kestrel-poker`: the library, `kestreld` and the check
programs) and `kestrel/app/` (`kestrel-poker-app`, the desktop app).

```
cargo build --release --workspace
cargo test --release --workspace          # every check, the self-tests and the server's hardening included
target/release/kestrel_selftest --vectors kestrel/tests/data --model models/ninemax/nm17 --pack pack
```

The self-test replays reference data written by the Python code in research's `scripts/` (in the private kestrel-research repository): `advisor_vectors.py` for 9-max, and `kestrel_hu_vectors.py` for 1,160 logged Slumbot decisions. For each decision it checks:
- the actor and the street;
- the legal actions and the raise sizes;
- the features and the network's output.

It also checks the payoffs and ICM, and for heads-up the blueprint's node, bucket, strategy and raise sizes. For platform tables it re-describes 1,922 self-played decisions as a platform would and must get the network's own answer exactly. It prints `PASS` only if all of them match.

`cargo test` also replays nm30's vectors (bounties) and nm37's (6-max cash, deep stacks, three empty seats).

The data it reads is the networks in `models/` (`models/ninemax/nm17/net.bin`) and the heads-up pack in `pack/`. The
pack is not in the repository; download it with `gh release download headsup-pack-run10`. Set `KESTREL_DATA` to read
`models/` and `pack/` from another folder.

`pack/` is the default heads-up model, `hu-blueprint` (run 10 since 0.6.1). Earlier packs unpacked into `packs/NAME/`
beside it are offered too, as `hu-blueprint-NAME`: the packages ship run 2 as `hu-blueprint-run2`. Choose one with
`model` when starting a table or asking for advice, or `kestreld play --model`. An extra pack must use the default's card
abstraction (run 2 and run 10 share it); one that does not is listed as unavailable.

The pack stores the heads-up strategy in 8 bits (`avg.u8`). Against training's 32-bit `avg.f32` that moves a decision
by at most about 1% (0.94% for run2's pack, 1.07% for run10's), below the 5% under which Kestrel drops an action
anyway, so releases ship the 8-bit file. Put `avg.f32` in the pack folder and Kestrel reads it instead.

CI (`.github/workflows/kestrel.yml`) runs formatting, clippy and the tests on Linux, macOS and Windows, and the
library's tests under AddressSanitizer.

## Layout

| Path | Contents |
|---|---|
| `kestrel/src/core/` | game state (port of `ninemax_engine.Tables`), ICM, network features and forward pass, search, play rules, heads-up blueprint and buckets |
| `kestrel/src/connectors/` | the codecs (`acpc` heads-up, `structured` tables), the session runners, the server, the JSON-RPC gateway, the database, the opponent book and gossip |
| `kestrel/src/bin/kestreld.rs` | kestreld, the program Kestrel ships; the other `kestrel/src/bin/` programs are checks the tests run |
| `kestrel/app/` | the desktop app (egui), a client of kestreld's API |
| `kestrel/web/` | the web page kestreld serves |
| `connectors/*.yaml` | connector files; `slumbot.yaml` is the worked example |
| `testplatform/` | PokerKit tournament platforms for testing table connectors: one 9-max table (`ninemax_platform.py`), several tables with the field reported (`mtt_platform.py`, and over a WebSocket `mtt_ws_platform.py`), and the WebSocket one (`ws_platform.py`) |
| `kestrel/tests/` | the integration tests; `kestrel/tests/data/` holds reference vectors from research's `scripts/advisor_vectors.py` |
| `scripts/` | packaging a release (`package.sh`) and the Linux desktop entry (`install-desktop.sh`) |
| `docker/` | the lab's compose file, deploy script and nginx site |
| `docs/` | the design and these pages |
| `assets/` | the logo: `logo.svg` (app icon), `logo-mark.svg` (the bird), `logo-animated.svg` (hovering, for busy states) |
