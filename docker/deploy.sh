#!/bin/sh
# Deploy Kestrel on the lab: the image CI built and tested (ghcr.io, after a one-time `docker login ghcr.io` with a
# read:packages token), or with --local an image built here from the source beside this script. The test platform's
# image is always built here (CI does not publish it).
#   sh docker/deploy.sh [--local] [TAG]        TAG: main (default), a version (0.4.0) or sha-abc1234
set -eu
cd "$(dirname "$0")"
# the default heads-up pack (headsup-pack-run10) and earlier ones offered beside it (packs/run2: headsup-pack-run2)
export KESTREL_PACK="${KESTREL_PACK:-$HOME/kestrel-packs/pack}"
export KESTREL_PACKS="${KESTREL_PACKS:-$HOME/kestrel-packs/packs}"
[ -f "$KESTREL_PACK/tree.tsv" ] || { echo "no heads-up pack at $KESTREL_PACK (gh release download headsup-pack-run10)" >&2; exit 1; }
mkdir -p "$KESTREL_PACKS"
if [ "${1:-}" = "--local" ]; then
  shift
  (cd .. && docker build -q -t kestrel:local .)
  export KESTREL_IMAGE=kestrel:local
else
  export KESTREL_IMAGE="ghcr.io/nodalytics/kestrel:${1:-main}"
  docker compose -f compose.yml pull kestrel
fi
(cd .. && docker build -q -f docker/testplatform.Dockerfile -t kestrel-testplatform:local .)
export KESTREL_TESTPLATFORM_IMAGE=kestrel-testplatform:local
docker compose -f compose.yml up -d
for i in $(seq 30); do
  docker compose -f compose.yml exec -T kestrel curl -fs http://127.0.0.1:8890/v1/health && echo && exit 0
  sleep 1
done
echo "Kestrel did not answer within 30 s: docker compose -f compose.yml logs kestrel" >&2
exit 1
