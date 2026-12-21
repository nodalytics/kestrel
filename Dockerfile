# syntax=docker/dockerfile:1
# Kestrel's server (kestreld) with the 9-max networks, the web app and the self-test, for the lab and CI.
# Build from the repo root:
#   docker build -t kestrel .
# The heads-up data pack (145 MB) is not in the image: mount it at /data/pack (heads-up tables need it, and so does
# the self-test). Earlier packs at /data/packs/NAME are offered as hu-blueprint-NAME (run2: headsup-pack-run2).

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
# rustautogui (the desktop connector) links X11 + Xtst + Xext on Linux
RUN apt-get update && apt-get install -y --no-install-recommends libx11-dev libxtst-dev libxext-dev \
    && rm -rf /var/lib/apt/lists/*
# portable x86-64 code (no target-cpu=native): CI builds the image on one machine and the lab runs it on another
RUN cargo build --release --locked --bin kestreld --bin kestrel_selftest \
    && mkdir -p /opt/kestrel/bin /opt/kestrel/share/kestrel/connectors \
    && cp target/release/kestreld target/release/kestrel_selftest /opt/kestrel/bin/ \
    && S=/opt/kestrel/share/kestrel \
    && cp -R kestrel/web $S/web && cp -R assets $S/assets && cp -R kestrel/tests/data $S/testdata \
    && cp connectors/*.yaml $S/connectors/ \
    && for m in nm51 nm51-pro nm51-pro2 nm46-pro nm25-pro nm46 nm25 nm17 nm30 nm37; do \
         mkdir -p $S/models/ninemax/$m && cp models/ninemax/$m/net.bin models/ninemax/$m/net.json $S/models/ninemax/$m/; \
       done

FROM ubuntu:24.04
# rustls and a bundled SQLite: no libssl, no libgomp. The X libraries are kestreld's runtime links (the desktop
# connector's screen capture and input go through X11/Xtst/Xext)
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    libx11-6 libxtst6 libxext6 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 kestrel \
    && mkdir -p /data && chown kestrel /data
COPY --from=build /opt/kestrel /opt/kestrel
USER kestrel
# /data holds everything that must survive a new image: kestrel.db, sessions, the access token and the pack
ENV HOME=/home/kestrel XDG_CONFIG_HOME=/data/config XDG_DATA_HOME=/data PATH=/opt/kestrel/bin:$PATH
VOLUME /data
WORKDIR /data
EXPOSE 8890
HEALTHCHECK --interval=60s --timeout=5s CMD curl -fs http://127.0.0.1:8890/v1/health || exit 1
ENTRYPOINT ["kestreld"]
# the same port inside and out: the server checks the Host header, port included (DNS rebinding)
CMD ["serve", "--port", "8890", "--lan", "on", "--ws-port", "0", \
     "--web", "/opt/kestrel/share/kestrel/web", "--assets", "/opt/kestrel/share/kestrel/assets", \
     "--connectors", "/opt/kestrel/share/kestrel/connectors", "--models", "/opt/kestrel/share/kestrel/models/ninemax", \
     "--pack", "/data/pack", "--out", "/data/sessions", "--db", "/data/kestrel.db", \
     "--connector-edits", "token"]
# --connector-edits token: every request reaches the container from Docker's network, never from 127.0.0.1, so without it
# no one could add a connector from the app; with it, any device holding the access token can (added ones are kept in
# /data/config/kestrel/connectors, in the volume)
