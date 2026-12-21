#!/bin/sh
# Deploy Kestrel on the lab: the image CI built and tested (ghcr.io, after a one-time `docker login ghcr.io` with a
# read:packages token), or with --local an image built here from the source beside this script. The test platform's
# image is always built here (CI does not publish it).
#   sh docker/deploy.sh [--local] [--clear-data] [TAG]   TAG: main (default), a version (0.4.0) or sha-abc1234
# The data volume (kestrel.db, sessions, the access token) is kept, and the database is copied to /data/backups/<time>
# first (the newest $KESTREL_BACKUPS, default 3). --clear-data then moves the database and the session folders to
# /data/archive/<time>, so the new server starts empty; delete the archive by hand when it is not wanted.
set -eu
cd "$(dirname "$0")"
local=0 clear=0
while [ $# -gt 0 ]; do
  case "$1" in
    --local) local=1 ;;
    --clear-data) clear=1 ;;
    *) break ;;
  esac
  shift
done
stamp=$(date -u +%Y%m%dT%H%M%SZ)
keep="${KESTREL_BACKUPS:-3}"
# the default heads-up pack (headsup-pack-run10) and earlier ones offered beside it (packs/run2: headsup-pack-run2)
export KESTREL_PACK="${KESTREL_PACK:-$HOME/kestrel-packs/pack}"
export KESTREL_PACKS="${KESTREL_PACKS:-$HOME/kestrel-packs/packs}"
[ -f "$KESTREL_PACK/tree.tsv" ] || { echo "no heads-up pack at $KESTREL_PACK (gh release download headsup-pack-run10)" >&2; exit 1; }
mkdir -p "$KESTREL_PACKS"
if [ "$local" = 1 ]; then
  (cd .. && docker build -q -t kestrel:local .)
  export KESTREL_IMAGE=kestrel:local
else
  export KESTREL_IMAGE="ghcr.io/nodalytics/kestrel:${1:-main}"
  docker compose -f compose.yml pull kestrel
fi
(cd .. && docker build -q -f docker/testplatform.Dockerfile -t kestrel-testplatform:local .)
export KESTREL_TESTPLATFORM_IMAGE=kestrel-testplatform:local
# stopped first (each table finishes its hand), so the copy is consistent whatever version wrote it
docker compose -f compose.yml stop kestrel 2>/dev/null || true
docker compose -f compose.yml run --rm --no-deps --entrypoint sh kestrel -c "
  set -e
  if [ -e /data/kestrel.db ]; then
    mkdir -p /data/backups/$stamp
    for f in /data/kestrel.db /data/kestrel.db-wal /data/kestrel.db-shm; do [ ! -e \$f ] || cp \$f /data/backups/$stamp/; done
    ls -1dt /data/backups/*/ | tail -n +$((keep + 1)) | xargs -r rm -rf
    echo backed up to /data/backups/$stamp
  fi
  if [ $clear = 1 ]; then
    mkdir -p /data/archive/$stamp
    for f in /data/kestrel.db /data/kestrel.db-wal /data/kestrel.db-shm /data/sessions; do [ ! -e \$f ] || mv \$f /data/archive/$stamp/; done
    echo 'cleared: the database and sessions are in /data/archive/$stamp'
  fi"
docker compose -f compose.yml up -d
for i in $(seq 30); do
  docker compose -f compose.yml exec -T kestrel curl -fs http://127.0.0.1:8890/v1/health && echo && exit 0
  sleep 1
done
echo "Kestrel did not answer within 30 s: docker compose -f compose.yml logs kestrel" >&2
exit 1
