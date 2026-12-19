# Docker (the lab)

`Dockerfile` builds the server with nm51, nm51-pro, nm51-pro2, nm46-pro, nm25-pro, nm46, nm25, nm17, nm30 and nm37 and the web app; CI (`kestrel-docker.yml`)
self-tests every image (nm17, nm30's bounties, nm37's cash) and pushes it to `ghcr.io/nodalytics/kestrel`.
`docker/compose.yml` runs it beside the test platform for unattended bot sessions:

```
sh docker/deploy.sh            # the image CI pushed (main), after a one-time docker login ghcr.io
sh docker/deploy.sh --local    # or build it on this machine
```

It listens on the host's `127.0.0.1:8890` only (the inside port is the same: the server checks the Host header,
port included). Everything it keeps is in the `kestrel-data` volume: `kestrel.db`, sessions and the access token.
Every visitor needs the token, since requests reach the container from the Docker network, not from its own
loopback. A domain in front of it (a tunnel or proxy) needs `--public-host NAME`: that name is served with the token
only, and writes only from `https://NAME`. A new image ends the bot sessions in play; start them again.

On the web at **https://kestrel.stbfarm.org**: the lab's nginx proxies it to the container
(`docker/nginx/kestrel.stbfarm.org.conf`, installed once with `sudo sh docker/install-nginx.sh`),
like poker.stbfarm.org. Only Cloudflare's addresses reach the site, the shutdown endpoint is refused there, and
Kestrel serves the name (`KESTREL_PUBLIC_HOSTS` in compose.yml) only with its access token: open
`https://kestrel.stbfarm.org/?token=...` once per device (the token: `docker exec kestrel-kestrel-1 cat
/data/config/kestrel/token` on the lab). Put Cloudflare Access in front as well.
