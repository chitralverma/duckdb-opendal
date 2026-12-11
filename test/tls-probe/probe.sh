#!/usr/bin/env bash
# Reads one public Parquet object from each host in hosts.txt, eight times in
# one query, with a new duckdb process per host. With --capture, it records the
# TLS handshakes with tcpdump (needs sudo) and prints kx_report.py's table.
#
# Usage: probe.sh <duckdb binary> [--capture]
set -u
duckdb=$1
capture=${2:-}
here=$(cd "$(dirname "$0")" && pwd)

if [ "$capture" = --capture ]; then
  pcap="${PCAP:-$(mktemp -d)/tls.pcap}"
  sudo tcpdump -i any -U -s 0 -w "$pcap" 'tcp port 443' &
  tcpdump_pid=$!
  sleep 3
fi

failed=0
while read -r service url; do
  files=$(for _ in 1 2 3 4 5 6 7 8; do printf "'%s'," "$url"; done)
  echo "== $service: $url"
  "$duckdb" -c "SELECT count(*) AS row_count FROM read_parquet([${files%,}]);" || failed=1
done <"$here/hosts.txt"

if [ "$capture" = --capture ]; then
  sleep 2
  sudo kill -INT "$tcpdump_pid"
  wait "$tcpdump_pid"
  sudo chown "$(id -u):$(id -g)" "$pcap"
  chmod 0644 "$pcap"
  ls -l "$pcap"
  sudo python3 "$here/kx_report.py" "$pcap" "$here/hosts.txt" || failed=1
fi
exit "$failed"
