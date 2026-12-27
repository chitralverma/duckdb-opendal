#!/bin/sh
set -eu

mc alias set local "$ENDPOINT" minioadmin minioadmin
mc mb --ignore-existing local/warehouse
mc mb --ignore-existing --with-versioning local/versioned
mc cp --recursive /fixtures/ local/warehouse/external/
