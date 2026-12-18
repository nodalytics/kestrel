# The C++ Kestrel's release pipeline (archived)

These are the GitHub Actions workflows that built, tested and released the C++ Kestrel, as they last ran from
`.github/workflows/`. GitHub runs only workflows in `.github/workflows/`, so here they are kept, not run.

- `kestrel.yml`: built and self-tested Kestrel on Linux, macOS and Windows (CMake, ctest, the Qt desktop app) on every
  change; on a `kestrel-v<version>` tag, published the GitHub Release with the three packages.
- `kestrel-release.yml`: run by hand. Checked that the version matched `server.cpp`'s `VERSION` and kestreld's MCP
  version, tagged `kestrel-v<version>` and started the two builds on the tag.
- `kestrel-docker.yml`: built the image from `kestrel/Dockerfile`, self-tested it, and pushed
  `ghcr.io/nodalytics/kestrel`.

Their paths (`kestrel/...`) are the C++ tree's before it moved here. The Rust Kestrel replaced these with workflows of
the same names; see `../PORTING.md` (section 5).
