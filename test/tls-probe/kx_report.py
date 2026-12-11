#!/usr/bin/env python3
"""Print the TLS key exchange of each handshake in a capture, per host.

A HelloRetryRequest is a ServerHello whose random is the RFC 8446 constant.

Usage: kx_report.py <capture.pcap> <hosts.txt>
"""
import collections
import os
import subprocess
import sys
from urllib.parse import urlparse

HRR_RANDOM = "cf21ad74e59a6111be1d8c021e65b891c2a211167abb8c5e079e09e2c8a8339c"
GROUPS = {
    0x0017: "secp256r1",
    0x0018: "secp384r1",
    0x001D: "X25519",
    0x0200: "MLKEM512",
    0x0201: "MLKEM768",
    0x0202: "MLKEM1024",
    0x11EB: "SecP256r1MLKEM768",
    0x11EC: "X25519MLKEM768",
}
FIELDS = [
    "tcp.stream",
    "tls.handshake.type",
    "tls.handshake.extensions_server_name",
    "tls.handshake.random",
    "tls.handshake.extensions_key_share_group",
    "tls.handshake.extensions_key_share_selected_group",
]


def group_names(values):
    names = []
    for value in filter(None, values.split(",")):
        try:
            names.append(GROUPS.get(int(value, 0), value))
        except ValueError:
            names.append(value)
    return names


def handshakes(pcap):
    command = ["tshark", "-2", "-r", pcap, "-Y", "tls.handshake.type == 1 || tls.handshake.type == 2"]
    command += ["-T", "fields", "-E", "separator=\t", "-E", "occurrence=a", "-E", "aggregator=,"]
    for field in FIELDS:
        command += ["-e", field]
    streams = collections.OrderedDict()
    result = subprocess.run(command, check=False, capture_output=True, text=True)
    if result.returncode != 0:
        sys.exit(f"tshark exited with {result.returncode}:\n{result.stderr}")
    for line in result.stdout.splitlines():
        stream, types, sni, random, groups, selected = (line.split("\t") + [""] * len(FIELDS))[: len(FIELDS)]
        state = streams.setdefault(stream, {"sni": "", "hellos": 0, "offered": [], "hrr": [], "group": ""})
        types = types.split(",")
        if "1" in types:
            state["hellos"] += 1
            state["sni"] = state["sni"] or sni
            if state["hellos"] == 1:
                state["offered"] = group_names(groups)
        if "2" in types:
            if random.lower().replace(":", "") == HRR_RANDOM:
                state["hrr"].append(",".join(group_names(selected or groups)))
            else:
                state["group"] = ",".join(group_names(groups)) or "TLS 1.2"
    return streams


def main():
    pcap, hosts_file = sys.argv[1:3]
    with open(hosts_file, encoding="utf-8") as handle:
        hosts = [(line.split()[0], urlparse(line.split()[1]).hostname) for line in handle if line.strip()]
    streams = handshakes(pcap)
    lines = [
        "| Service | Host | Handshakes | HelloRetryRequests | First key shares | HRR asks for | Negotiated group |",
        "| --- | --- | ---: | ---: | --- | --- | --- |",
    ]
    for service, host in hosts:
        mine = [s for s in streams.values() if s["sni"] == host]
        offered = sorted({" + ".join(s["offered"]) for s in mine})
        asked = sorted({g for s in mine for g in s["hrr"]})
        negotiated = sorted({s["group"] for s in mine})
        cells = [service, f"`{host}`", str(len(mine)), str(sum(len(s["hrr"]) for s in mine))]
        cells += ["; ".join(offered), "; ".join(asked) or "-", "; ".join(negotiated)]
        lines.append("| " + " | ".join(cells) + " |")
    table = "\n".join(lines)
    print(table)
    for stream, state in streams.items():
        print(f"stream {stream}: {state}")
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as handle:
            handle.write("### TLS key exchange\n\n" + table + "\n")


if __name__ == "__main__":
    main()
