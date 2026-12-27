#!/bin/sh
# Configures MiniDFS advertised DataNode/KMS ports and a temporary HADOOP_CONF_DIR
# for the client command.
set -eu
exec python3 "$(dirname "$0")/client.py" "$@"
