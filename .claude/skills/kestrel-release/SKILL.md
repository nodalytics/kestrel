---
name: kestrel-release
description: Ship Kestrel — build it, run the whole test suite, bump the version and run the release workflow that tags kestrel-v<version> and builds Linux, macOS and Windows packages, then deploy it on the lab. Model releases (gate, package, publish) are done from the kestrel-research repository, not here. Use it whenever the user says ship, release, publish, tag, bump the version or cut a build, and before any change to what Kestrel plays by default.
---

# Releasing Kestrel

Kestrel builds are GitHub releases named `kestrel-v<version>`, holding the Linux, macOS and Windows packages.
Model releases (`model-<name>-v<version>`) are made from the private kestrel-research repository, which has the gate,
package and publish steps. Kestrel is not published to crates.io.

The heads-up data pack (`headsup-pack-run10`) is a release that the builds download; locally it is `pack/` (a link to
the research run's pack).

Kestrel is a Cargo workspace: `kestrel/` (the library, kestreld and the check programs) and `kestrel/app/` (the desktop
app). Build and test on the lab, where the toolchain is (`export PATH=$HOME/.cargo/bin:$PATH`).

## Kestrel itself

1. **Build and lint, from the committed tree:** test a copy made with `git archive`, not the shared checkout, which
   other sessions change under you.
   - `cargo fmt --all --check`
   - `cargo clippy --release --locked --workspace --all-targets -- -D warnings`. Lints differ by system (code gated
     to one OS is unused on the others), so a clean Linux run does not clear macOS or Windows; CI checks all three.
2. **Tests, all of them:** `cargo test --release --locked --workspace`. It runs the self-test on the network's test
   vectors, the re-solver against the reference, the heads-up checks, the server check (`kestrel/tests/server_check.sh`)
   and gossip between three kestreld processes. Then a live smoke test: `kestreld serve --port <free> --lan off --pack
   pack --models models/ninemax --web kestrel/web`, then `/v1/health`, `/v1/engines` (the models available, practice
   true) and one practice table. Stop the test server by its port's PID.
3. **Version:** set `version` in `kestrel/Cargo.toml` and `kestrel/app/Cargo.toml` (kestreld reports it from there).
   The release workflow refuses a mismatch or an existing tag.
4. **CI green on every job:** Linux, macOS, Windows and the sanitizers, on the commit being released. A finished run is
   not a passing one: check each job's conclusion.
5. **Release:** run the `kestrel-release` workflow by hand on GitHub:
   `gh workflow run kestrel-release.yml -f version=<V> [-f ref=main] [-f dry_run=true]`.
   - Do a dry run first.
   - It tags `kestrel-v<V>` and starts the build workflow, which runs the tests and attaches the three packages to
     the release.
   - To redo a failed release: `gh release delete kestrel-v<V> --cleanup-tag`, then run it again.
6. **Watch it finish:** `gh run list --workflow kestrel.yml`. Then check that the release has all three platforms
   (`gh release view kestrel-v<V>`).

## Deploying on the lab

From the lab's checkout (`~/kestrel-server/kestrel`, on `main`): tag the running image for a way back
(`docker tag kestrel:local kestrel:<old>-rollback`), then `sh docker/deploy.sh --local`. It builds the image, restarts
the server and its test platform, and waits for `/v1/health` to give the new version. Running sessions stop with
the restart; the data volume (database, sessions, access token) is kept.

## Rules that ship with it

- A play rule (like the early-shove rule) is changed only on replicated evidence (model-judging), and its doc entry is
  updated in the same commit.
