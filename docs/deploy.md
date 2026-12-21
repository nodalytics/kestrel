# Docker (the lab)

`Dockerfile` builds the server with nm51, nm51-pro, nm51-pro2, nm46-pro, nm25-pro, nm46, nm25, nm17, nm30 and nm37 and the web app; CI (`kestrel-docker.yml`)
self-tests every image (nm17, nm30's bounties, nm37's cash) and pushes it to `ghcr.io/nodalytics/kestrel`.
`docker/compose.yml` runs it beside the test platform for unattended bot sessions:

```
sh docker/deploy.sh            # the image CI pushed (main), after a one-time docker login ghcr.io
sh docker/deploy.sh --local    # or build it on this machine
sh docker/deploy.sh --local --clear-data   # the same, starting with an empty database and no sessions
```

It listens on the host's `127.0.0.1:8890` only (the inside port is the same: the server checks the Host header,
port included). Everything it keeps is in the `kestrel-data` volume: `kestrel.db`, sessions and the access token.
Every visitor needs the token, since requests reach the container from the Docker network, not from its own
loopback. A domain in front of it (a tunnel or proxy) needs `--public-host NAME`: that name is served with the token
only, and writes only from `https://NAME`. A new image ends the bot sessions in play; start them again.

**Data across deploys.** The volume outlives every image, so a redeploy keeps the database, the session folders and the
token. Each deploy stops the old server first (60 s for the tables to finish their hands and write their summaries),
copies the database to `/data/backups/<time>/` (the newest 3, or `KESTREL_BACKUPS`), then starts the new one.
`--clear-data` then moves the database and `sessions/` to `/data/archive/<time>/`, so the new server starts empty;
nothing is deleted, so remove an archive by hand once it is not wanted. To go back, stop the server and copy a backup's
files over `/data/kestrel.db*`. A Kestrel older than the database's schema refuses to open it rather than relabel it.
`kestreld db backup FILE` copies the database while the server runs. Table ids continue after the highest session
folder, so a new server never appends to an old session (until 0.6.1 they restarted at 1 and did: on the lab, row 68's
38,566 hands mix several tables).

On the web at **https://kestrel.stbfarm.org**: the lab's nginx proxies it to the container
(`docker/nginx/kestrel.stbfarm.org.conf`, installed once with `sudo sh docker/install-nginx.sh`),
like poker.stbfarm.org. Only Cloudflare's addresses reach the site, the shutdown endpoint is refused there, and
Kestrel serves the name (`KESTREL_PUBLIC_HOSTS` in compose.yml) only with its access token: open
`https://kestrel.stbfarm.org/?token=...` once per device (the token: `docker exec kestrel-kestrel-1 cat
/data/config/kestrel/token` on the lab). Put Cloudflare Access in front as well.
