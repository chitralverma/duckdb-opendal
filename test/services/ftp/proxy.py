#!/usr/bin/env python3
"""Local FTP/FTPS control proxy for `test/services/ftp/`.

Docker and `run_tiers.py --tier-backend` publish the container's FTP control
and passive data ports on OS-assigned ports. FTP servers advertise their
container passive port in `227` (`PASV`) and `229` (`EPSV`) replies, so this
proxy forwards control connections to port `2121`, upgrades both legs to TLS on
`AUTH TLS` / `234`, and rewrites `227` / `229` replies to the matching
published passive host and port.
"""

import asyncio
import contextlib
import os
import re
import shutil
import socket
import ssl
import subprocess
import sys
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
CA_PATH = os.path.join(HERE, "ca.crt")
CERT_PATH = os.path.join(HERE, "tls.crt")
KEY_PATH = os.path.join(HERE, "tls.key")
TIER_VAR = re.compile(r"^OPENDAL_TIER_ADDRESS_FTP_(\d+)$")
PASV_RE = re.compile(rb"^(227\b.*?\()(\d+),(\d+),(\d+),(\d+),(\d+),(\d+)(\).*)$", re.DOTALL)
EPSV_RE = re.compile(rb"^(229\b.*?\(\|\|\|)(\d+)(\|\).*)$", re.DOTALL)


def parse_host_port(value):
    host, port = value.rsplit(":", 1)
    return host, int(port)


def load_tier_ports():
    ports = {}
    for name, value in os.environ.items():
        match = TIER_VAR.match(name)
        if match:
            host, port = parse_host_port(value)
            ports[int(match.group(1))] = (socket.gethostbyname(host), port)
    control = ports.pop(2121, None)
    if control is None or not ports:
        sys.exit("ftp proxy requires OPENDAL_TIER_ADDRESS_FTP_2121 and at least one passive port")
    return control, ports


def rewrite_reply(line, passive_map):
    match = PASV_RE.match(line)
    if match:
        container_port = (int(match.group(6)) << 8) | int(match.group(7))
        target = passive_map.get(container_port)
        if target is not None:
            host, local_port = target
            octets = host.replace(".", ",")
            addr = f"{octets},{local_port >> 8},{local_port & 0xFF}".encode("ascii")
            return match.group(1) + addr + match.group(8)
        return line
    match = EPSV_RE.match(line)
    if match:
        container_port = int(match.group(2))
        target = passive_map.get(container_port)
        if target is not None:
            host, local_port = target
            if host == "127.0.0.1":
                return match.group(1) + str(local_port).encode("ascii") + match.group(3)
    return line


def set_nodelay(transport):
    sock = transport.get_extra_info("socket")
    if sock is not None:
        with contextlib.suppress(OSError):
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)


class Session:
    def __init__(self, loop, upstream_addr, passive_map, server_ssl, client_ssl, tasks):
        self.loop = loop
        self.upstream_addr = upstream_addr
        self.passive_map = passive_map
        self.server_ssl = server_ssl
        self.client_ssl = client_ssl
        self.tasks = tasks
        self.client_transport = None
        self.client_protocol = None
        self.upstream_transport = None
        self.upstream_protocol = None
        self.pending_auth = False
        self.tls_active = False
        self.tls_upgrading = False
        self.pending_to_upstream = bytearray()
        self.pending_to_client = bytearray()
        self.closed = False

    def spawn(self, coro):
        task = self.loop.create_task(coro)
        self.tasks.add(task)
        task.add_done_callback(self.tasks.discard)
        return task

    def close(self):
        if self.closed:
            return
        self.closed = True
        for transport in (self.client_transport, self.upstream_transport):
            if transport is not None and not transport.is_closing():
                transport.close()

    def send_to_upstream(self, data):
        if self.closed:
            return
        if self.tls_upgrading or self.upstream_transport is None:
            self.pending_to_upstream.extend(data)
            return
        self.upstream_transport.write(data)

    def send_to_client(self, data):
        if self.closed:
            return
        if self.tls_upgrading or self.client_transport is None:
            self.pending_to_client.extend(data)
            return
        self.client_transport.write(data)

    async def connect_upstream(self):
        try:
            transport, protocol = await asyncio.wait_for(
                self.loop.create_connection(lambda: UpstreamProtocol(self), *self.upstream_addr),
                timeout=15,
            )
        except (asyncio.TimeoutError, OSError):  # noqa: UP041
            self.close()
            return
        if self.closed:
            transport.close()
            return
        set_nodelay(transport)
        self.upstream_transport = transport
        self.upstream_protocol = protocol
        if self.pending_to_upstream:
            self.upstream_transport.write(bytes(self.pending_to_upstream))
            self.pending_to_upstream.clear()
        if self.client_transport is not None and not self.client_transport.is_closing():
            self.client_transport.resume_reading()

    async def upgrade_tls(self):
        if self.closed or self.client_transport is None or self.upstream_transport is None:
            return
        try:
            client_tls, upstream_tls = await asyncio.gather(
                self.loop.start_tls(
                    self.client_transport,
                    self.client_protocol,
                    self.server_ssl,
                    server_side=True,
                ),
                self.loop.start_tls(
                    self.upstream_transport,
                    self.upstream_protocol,
                    self.client_ssl,
                    server_hostname="127.0.0.1",
                ),
            )
        except (asyncio.TimeoutError, OSError, ssl.SSLError):  # noqa: UP041
            self.close()
            return
        if self.closed or client_tls is None or upstream_tls is None:
            for transport in (client_tls, upstream_tls):
                if transport is not None and not transport.is_closing():
                    transport.close()
            self.close()
            return
        self.client_transport = client_tls
        self.upstream_transport = upstream_tls
        self.tls_upgrading = False
        if self.pending_to_upstream:
            self.upstream_transport.write(bytes(self.pending_to_upstream))
            self.pending_to_upstream.clear()
        if self.pending_to_client:
            self.client_transport.write(bytes(self.pending_to_client))
            self.pending_to_client.clear()


class ClientProtocol(asyncio.Protocol):
    def __init__(self, session):
        self.session = session
        self.cmd_buf = bytearray()

    def connection_made(self, transport):
        if self.session.client_transport is not None:
            self.session.client_transport = transport
            return
        set_nodelay(transport)
        transport.pause_reading()
        self.session.client_transport = transport
        self.session.client_protocol = self
        self.session.spawn(self.session.connect_upstream())

    def data_received(self, data):
        if self.session.closed:
            return
        if not self.session.tls_active:
            self.cmd_buf.extend(data)
            while b"\n" in self.cmd_buf:
                idx = self.cmd_buf.index(b"\n") + 1
                line = bytes(self.cmd_buf[:idx]).strip().upper()
                del self.cmd_buf[:idx]
                if line in (b"AUTH TLS", b"AUTH SSL"):
                    self.session.pending_auth = True
        self.session.send_to_upstream(data)

    def eof_received(self):
        self.session.close()
        return False

    def connection_lost(self, exc):
        self.session.close()


class UpstreamProtocol(asyncio.Protocol):
    def __init__(self, session):
        self.session = session
        self.reply_buf = bytearray()

    def data_received(self, data):
        if self.session.closed or self.session.client_transport is None:
            return
        self.reply_buf.extend(data)
        while b"\n" in self.reply_buf:
            idx = self.reply_buf.index(b"\n") + 1
            line = bytes(self.reply_buf[:idx])
            del self.reply_buf[:idx]
            out = rewrite_reply(line, self.session.passive_map)
            if not self.session.tls_active and self.session.pending_auth:
                if line.startswith(b"234 "):
                    self.session.pending_auth = False
                    self.session.tls_active = True
                    self.session.tls_upgrading = True
                    self.session.client_transport.pause_reading()
                    self.session.upstream_transport.pause_reading()
                    self.session.client_transport.write(out)
                    self.session.spawn(self.session.upgrade_tls())
                    return
                if len(line) >= 4 and line[:3].isdigit() and line[3:4] == b" ":
                    self.session.pending_auth = False
            self.session.send_to_client(out)

    def eof_received(self):
        self.session.close()
        return False

    def connection_lost(self, exc):
        self.session.close()


def start_proxy(control_addr, passive_map):
    server_ssl = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    server_ssl.load_cert_chain(certfile=CERT_PATH, keyfile=KEY_PATH)
    client_ssl = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    client_ssl.load_verify_locations(cafile=CA_PATH)

    loop = asyncio.new_event_loop()
    servers = []
    tasks = set()

    def run_loop():
        asyncio.set_event_loop(loop)
        try:
            loop.run_forever()
        finally:
            servers.clear()

    thread = threading.Thread(target=run_loop, daemon=True)
    thread.start()

    async def listen():
        def factory():
            session = Session(loop, control_addr, passive_map, server_ssl, client_ssl, tasks)
            return ClientProtocol(session)

        server = await loop.create_server(factory, "127.0.0.1", 0, family=socket.AF_INET)
        servers.append(server)
        return server.sockets[0].getsockname()[1]

    proxy_port = asyncio.run_coroutine_threadsafe(listen(), loop).result()

    def stop():
        def shutdown():
            for server in servers:
                server.close()
            for task in tuple(tasks):
                task.cancel()
            loop.stop()

        loop.call_soon_threadsafe(shutdown)
        thread.join(timeout=5)

    return proxy_port, stop


def main():
    argv = sys.argv[1:]
    if argv and argv[0] == "--":
        argv = argv[1:]
    if not argv:
        sys.exit("usage: proxy.py -- <command> [args ...]")
    control_addr, passive_map = load_tier_ports()
    proxy_port, stop = start_proxy(control_addr, passive_map)
    authority = f"127.0.0.1:{proxy_port}"
    env = os.environ.copy()
    env.update(
        {
            "OPENDAL_BASE": f"ftp://{authority}/odfs",
            "OPENDAL_EXTERNAL_BASE": f"ftp://{authority}/external",
            "OPENDAL_FTP_AUTHORITY": authority,
            "SSL_CERT_FILE": CA_PATH,
        }
    )
    argv = [shutil.which(argv[0]) or argv[0], *argv[1:]]
    try:
        return subprocess.run(argv, env=env, check=False).returncode
    finally:
        stop()


if __name__ == "__main__":
    sys.exit(main())
