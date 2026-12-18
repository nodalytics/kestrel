---
name: kestrel-release
description: Ship Kestrel — rebuild it, run its self-tests and the resolver parity check, bump the version and run the release workflow that tags kestrel-v<version> and builds Linux, macOS and Windows packages. Model releases (gate, package, publish) are done from the kestrel-research repository, not here. Use it whenever the user says ship, release, publish, tag, bump the version or cut a build, and before any change to what Kestrel plays by default.
---

# Releasing Kestrel

Kestrel builds are GitHub releases named `kestrel-v<version>`, holding the Linux, macOS and Windows packages.
Model releases (`model-<name>-v<version>`) are made from the private kestrel-research repository, which has the gate,
package and publish steps.

The heads-up data pack (`headsup-pack-run2`) is a release that the builds download.

## Kestrel itself

1. **Rebuild from current code:** `cmake -S . -B build && cmake --build build -j8`. Before testing, compare a binary's date with
   `git log -1 -- core connectors`.
2. **Tests, all of them:**
   - `ctest --test-dir build --output-on-failure`;
   - `kestrel_selftest --vectors DIR --model MODEL_DIR --pack PACK_DIR` (Python-C++ parity on the network's test
     vectors);
   - `kestrel_resolve_check --vectors FILE --run DIR --iters 500` (the C++ re-solver against the reference);
   - a live smoke test: `kestreld serve --port <free> --lan off --pack pack --models models/ninemax`, then
     `/v1/health`, `/v1/engines` (the models available, practice true) and one practice table.

   Stop the test server by its port's PID.
3. **Version:** bump `VERSION` in `connectors/src/server.cpp`, and kestreld's MCP version to match. The
   release workflow refuses a mismatch or an existing tag.
4. **Release:** run the `kestrel-release` workflow by hand on GitHub:
   `gh workflow run kestrel-release.yml -f version=<V> [-f ref=main] [-f dry_run=true]`.
   - Do a dry run first.
   - It tags `kestrel-v<V>` and starts the build workflow, which runs ctest and attaches the three packages to the
     release.
   - To redo a failed release: `gh release delete kestrel-v<V> --cleanup-tag`, then run it again.
5. **Watch it finish:** `gh run list --workflow kestrel.yml`. Then check that the release has all three platforms
   (`gh release view kestrel-v<V>`).

## Rules that ship with it

- A play rule (like the early-shove rule) is changed only on replicated evidence (model-judging), and its doc entry is
  updated in the same commit.
