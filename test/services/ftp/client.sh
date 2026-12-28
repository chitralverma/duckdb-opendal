#!/bin/sh
# Runs a test command behind a local FTP/FTPS control proxy that rewrites
# container passive ports (`227`/`229`) to the host-published ports.
set -eu
exec python3 "$(dirname "$0")/proxy.py" -- "$@"
