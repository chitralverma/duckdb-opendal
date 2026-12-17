#!/bin/sh
# Runs a test command like a user whose SSH agent holds `client_key`. The key is a
# test value that only the tier server accepts, not a secret.
set -eu
case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) exec "$@" ;;
esac
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
# `ssh-add` refuses a key file that other users can read, and git checks out mode 0644.
ssh-agent -a "$dir/agent.sock" sh -c 'ssh-add -q - < "$1" && shift && exec "$@"' sh "$(dirname "$0")/client_key" "$@"
