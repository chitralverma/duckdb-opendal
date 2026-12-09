#!/bin/sh
# Floci GCP has no seed hooks, so this runs in a curl container.
set -eu

curl -sS -o /dev/null -X POST "$ENDPOINT/storage/v1/b?project=floci-local" \
  -H 'Content-Type: application/json' -d '{"name":"warehouse"}'
for fixture in /fixtures/*; do
  curl -sSf -o /dev/null --data-binary "@$fixture" \
    "$ENDPOINT/upload/storage/v1/b/warehouse/o?uploadType=media&name=external/${fixture##*/}"
done
