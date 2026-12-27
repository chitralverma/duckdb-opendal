#!/usr/bin/env python3
"""Configure MiniDFS advertised ports and HADOOP_CONF_DIR, then run the client command."""

import json
import os
import subprocess
import sys
import tempfile
import urllib.request
from xml.sax.saxutils import escape

HDFS_SITE_TEMPLATE = """<?xml version="1.0" encoding="UTF-8"?>
<configuration>
  <property>
    <name>dfs.nameservices</name>
    <value>odfs-ns</value>
  </property>
  <property>
    <name>dfs.ha.namenodes.odfs-ns</name>
    <value>nn1</value>
  </property>
  <property>
    <name>dfs.namenode.rpc-address.odfs-ns.nn1</name>
    <value>{namenode}</value>
  </property>
  <property>
    <name>dfs.client.failover.proxy.provider.odfs-ns</name>
    <value>org.apache.hadoop.hdfs.server.namenode.ha.ConfiguredFailoverProxyProvider</value>
  </property>
  <property>
    <name>fs.defaultFS</name>
    <value>viewfs://odfs-view</value>
  </property>
  <property>
    <name>fs.viewfs.mounttable.odfs-view.link./view</name>
    <value>hdfs://odfs-ns/odfs/svc/view</value>
  </property>
  <property>
    <name>fs.viewfs.mounttable.odfs-view.linkFallback</name>
    <value>hdfs://odfs-ns/</value>
  </property>
</configuration>
"""


def require_env(name: str) -> str:
    value = os.environ.get(name, "").strip()
    if not value:
        sys.exit(f"{name} is not set")
    return value


def advertise(control_addr: str, datanode_addr: str, kms_addr: str) -> None:
    payload = json.dumps({"datanodes": [datanode_addr], "kms": kms_addr}).encode()
    request = urllib.request.Request(
        f"http://{control_addr}/_minidfs/advertise",
        data=payload,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=30) as response:
        if response.status != 200:
            sys.exit(f"MiniDFS advertise failed with HTTP {response.status}")


def main() -> int:
    if len(sys.argv) < 2:
        sys.exit("usage: client.py <command> [args ...]")
    nn_addr = require_env("OPENDAL_TIER_ADDRESS_MINIDFS_9000")
    dn_addr = require_env("OPENDAL_TIER_ADDRESS_MINIDFS_9866")
    kms_addr = require_env("OPENDAL_TIER_ADDRESS_MINIDFS_9600")
    http_addr = require_env("OPENDAL_TIER_ADDRESS_MINIDFS_9870")

    advertise(http_addr, dn_addr, kms_addr)

    with tempfile.TemporaryDirectory(prefix="opendal-hdfs-conf-") as conf_dir:
        site_path = os.path.join(conf_dir, "hdfs-site.xml")
        with open(site_path, "w", encoding="utf-8") as handle:
            handle.write(HDFS_SITE_TEMPLATE.format(namenode=escape(nn_addr)))
        env = {**os.environ, "HADOOP_CONF_DIR": conf_dir, "HADOOP_USER_NAME": "root"}
        cmd = list(sys.argv[1:])
        if os.name == "nt":
            cmd[0] = os.path.normpath(cmd[0])
            if not os.path.exists(cmd[0]) and os.path.exists(cmd[0] + ".exe"):
                cmd[0] += ".exe"
        return subprocess.run(cmd, env=env, check=False).returncode


if __name__ == "__main__":
    sys.exit(main())
