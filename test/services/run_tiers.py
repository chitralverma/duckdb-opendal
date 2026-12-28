#!/usr/bin/env python3
"""Run every SQL test tier, the way CI does.

Each directory `test/services/<svc>/` with a config is a tier of one kind:

  local     config.json only: make test-common-<svc>
  emulator  docker-compose.yml: make <svc>-up, test-common-<svc>, then always
            <svc>-down, so that no container or volume outlives its tier
  cloud     config.template.json: make test-common-<svc>, which skips without
            credentials (see render_config.py)

The plan prints first. Every tier runs, also after a failure, and then one
result line prints per tier. The exit code is 1 if a tier failed.

`--have-secrets false` drops the cloud tiers, and `--have-containers false`
drops the emulator tiers. The plan lists them as not run.

A tier backend runs the emulator tiers for a machine without Docker:

  --serve ADDRESS       runs `make <svc>-up` for every emulator tier, then
                        forwards each published port from a free port on
                        ADDRESS, and serves the ports of each tier as JSON on
                        port TIER_BACKEND_PORT of ADDRESS, until it is stopped.
  --tier-backend HOST   runs the emulator tiers at the same time against the
                        tier backend that the tailnet knows as HOST. It forwards each port of
                        the backend from a free port on 127.0.0.1, because some
                        emulators answer only a loopback Host header. A tier whose config
                        does not read `OPENDAL_TIER_ADDRESS*` directly gets the backend
                        address as-is, so a client proxy does not add a second local hop.

`--results FILE` writes the result of each tier to FILE as JSON. `--summary DIR`
prints one Markdown table of the files `DIR/<target>.json` of the targets.

Usage:
  run_tiers.py [--have-secrets true|false] [--have-containers true|false]
               [--tier-backend HOST] [--results FILE] [service ...]
  run_tiers.py --serve ADDRESS
  run_tiers.py --summary DIR target ...
"""

import argparse
import asyncio
import concurrent.futures
import contextlib
import functools
import http.client
import http.server
import json
import os
import re
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import urllib.request

import render_config

IN_ACTIONS = os.environ.get("GITHUB_ACTIONS") == "true"
KINDS = {
    "local": "nothing to start",
    "emulator": "docker compose",
    "cloud": "real account",
}
DESCRIPTION_BACKEND = re.compile(r"\(([^()]*)\)\s*$")
TIER_ADDRESS_VAR = re.compile(r"^OPENDAL_TIER_ADDRESS\w*$")
TIER_ADDRESS = re.compile(r"^export (OPENDAL_TIER_ADDRESS\w*)=\S+:(\d+)$")
PING_PONG = re.compile(r"\bvia (DERP\([^)]+\)|\S+) in (\S+)")
TIER_BACKEND_PORT = 4000
TIER_BACKEND_WAIT = 30 * 60
TIER_ADDRESSES_DIR = "build/tier-addresses"


def backend(config):
    """The "(...)" that ends a config's description."""
    with open(config, encoding="utf-8") as handle:
        match = DESCRIPTION_BACKEND.search(json.load(handle).get("description", ""))
    return match.group(1).strip() if match else ""


def kind(service):
    directory = os.path.join(render_config.SERVICES_DIR, service)
    if os.path.exists(os.path.join(directory, "docker-compose.yml")):
        return "emulator"
    if render_config.is_template(render_config.config_path(service)):
        return "cloud"
    return "local"


def discover():
    services = []
    for name in os.listdir(render_config.SERVICES_DIR):
        config = render_config.config_path(name)
        if os.path.exists(config):
            services.append({"name": name, "kind": kind(name), "backend": backend(config)})
    order = list(KINDS)
    return sorted(services, key=lambda s: (order.index(s["kind"]), s["name"]))


def plan(have_secrets, have_containers):
    """(services to run, services this run cannot start with a "not_run" reason), in plan order.

    Without Linux containers, only a tier backend runs the emulator tiers, and it needs secrets.
    """
    not_run = {
        "cloud": None if have_secrets else "no secrets",
        "emulator": None if have_containers else "no Linux containers" if have_secrets else "no secrets",
    }
    services, dropped = [], []
    for service in discover():
        reason = not_run.get(service["kind"])
        if reason:
            dropped.append({**service, "not_run": reason})
        else:
            services.append(service)
    return services, dropped


def table(services, dropped, kinds):
    width = max((len(s["name"]) for s in services + dropped), default=0)
    lines = []
    for name, needs in kinds.items():
        group = [s for s in services if s["kind"] == name]
        if group:
            lines.append(f"{name} ({needs}): {len(group)}")
            lines.extend(f"  {s['name']:<{width}}  {s['backend']}".rstrip() for s in group)
    for reason in dict.fromkeys(s["not_run"] for s in dropped):
        group = [s for s in dropped if s["not_run"] == reason]
        lines.append(f"not run ({reason} in this run): {len(group)}")
        lines.extend(f"  {s['name']:<{width}}  {s['backend']}".rstrip() for s in group)
    return "\n".join(lines)


def make(target, *variables, capture=False, log=None):
    """Whether `make target` passed, or with `capture`, its stdout (None if it failed).

    With `log`, a list, the command and its output go to `log` instead of the console.
    """
    command = ["make", target, *variables]
    if log is not None:
        run = subprocess.run(
            command,
            check=False,
            cwd=render_config.REPO_ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        log.append(f"$ {shlex.join(command)}\n{run.stdout}")
        return run.returncode == 0
    print(f"$ {shlex.join(command)}", flush=True)
    stdout = subprocess.PIPE if capture else None
    run = subprocess.run(
        command,
        check=False,
        cwd=render_config.REPO_ROOT,
        stdout=stdout,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if not capture:
        return run.returncode == 0
    print(run.stdout, end="" if run.stdout.endswith("\n") or not run.stdout else "\n", flush=True)
    return run.stdout if run.returncode == 0 else None


def utc_now():
    return time.strftime("%H:%M:%SZ", time.gmtime())


def format_duration(seconds):
    total = round(seconds)
    if total < 60:
        return f"{total}s"
    minutes, rem = divmod(total, 60)
    return f"{minutes}m{rem:02d}s"


def ping_summary(host):
    """Short path and RTT summary (no IPs) from `tailscale ping`, or empty string."""
    try:
        run = subprocess.run(
            ["tailscale", "ping", "-c", "5", "--timeout=3s", host],
            check=False,
            capture_output=True,
            text=True,
            timeout=20,
        )
    except (subprocess.SubprocessError, OSError):
        return ""
    for line in reversed(run.stdout.splitlines()):
        match = PING_PONG.search(line)
        if match:
            hop = match.group(1) if match.group(1).startswith("DERP(") else "direct"
            return f"{hop}, {match.group(2)}"
    return ""


def forward(listen_host, target_host, ports):
    """Forward TCP from `listen_host` to `target_host` in a background thread.

    `ports` maps each target port to its listen port; 0 takes a free port.
    Returns the same map with the listen ports in use.
    """
    loop = asyncio.new_event_loop()
    # asyncio.start_server keeps no strong ref to per-client tasks; hold servers and tasks so GC cannot drop them.
    servers = []
    tasks = set()

    def run_loop():
        asyncio.set_event_loop(loop)
        try:
            loop.run_forever()
        finally:
            servers.clear()

    threading.Thread(target=run_loop, daemon=True).start()

    async def pipe(reader, writer):
        while True:
            try:
                data = await reader.read(1 << 16)
            except OSError:
                break
            if not data:
                break
            try:
                writer.write(data)
                await writer.drain()
            except OSError:
                return
        with contextlib.suppress(OSError):
            if writer.can_write_eof():
                writer.write_eof()

    async def close(stream):
        stream.close()
        try:
            await asyncio.wait_for(stream.wait_closed(), timeout=5)
        except (asyncio.TimeoutError, OSError):  # noqa: UP041
            stream.transport.abort()

    async def connect(target_port, reader, writer):
        target_writer = None
        try:
            target_reader, target_writer = await asyncio.wait_for(
                asyncio.open_connection(target_host, target_port), timeout=30
            )
            for stream in (writer, target_writer):
                sock = stream.get_extra_info("socket")
                if sock is not None:
                    with contextlib.suppress(OSError):
                        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            await asyncio.gather(pipe(reader, target_writer), pipe(target_reader, writer))
        except (asyncio.TimeoutError, OSError):  # noqa: UP041
            pass
        finally:
            streams = [s for s in (writer, target_writer) if s is not None]
            await asyncio.gather(*(close(s) for s in streams))

    def accept(target_port, reader, writer):
        task = loop.create_task(connect(target_port, reader, writer))
        tasks.add(task)
        task.add_done_callback(tasks.discard)

    async def listen():
        listening = {}
        for target_port, listen_port in ports.items():
            server = await asyncio.start_server(
                functools.partial(accept, target_port), listen_host, listen_port, family=socket.AF_INET
            )
            servers.append(server)
            listening[target_port] = server.sockets[0].getsockname()[1]
        return listening

    return asyncio.run_coroutine_threadsafe(listen(), loop).result()


def serve(address):
    """Start every emulator tier and serve it on `address` until stopped."""
    tiers = {}
    server = None
    if not IN_ACTIONS:
        signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(SystemExit(0)))
    try:
        for service in discover():
            if service["kind"] == "emulator":
                name = service["name"]
                started = utc_now()
                t0 = time.monotonic()
                group(f"{name} up")
                try:
                    stdout = make(f"{name}-up", capture=True)
                    matches = [TIER_ADDRESS.match(line) for line in (stdout or "").splitlines()]
                    addresses = {m.group(1): int(m.group(2)) for m in matches if m}
                    if stdout is None or not addresses:
                        make(f"{name}-down")
                        tiers[name] = None
                    else:
                        tiers[name] = addresses
                finally:
                    endgroup()
                status = "up" if tiers.get(name) is not None else "failed (up)"
                print(
                    f"{name}: {status} in {format_duration(time.monotonic() - t0)} ({started} -> {utc_now()})",
                    flush=True,
                )
        ports = {port for addresses in tiers.values() if addresses for port in addresses.values()}
        served = forward(address, "127.0.0.1", dict.fromkeys(ports, 0))
        advertised = {
            name: None if addresses is None else {variable: served[port] for variable, port in addresses.items()}
            for name, addresses in tiers.items()
        }
        body = json.dumps(advertised).encode()

        class Tiers(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        for name, addresses in advertised.items():
            print(f"  {name}: {'up' if addresses is not None else 'failed (up)'}")
        print(f"Serving {len(advertised)} tiers until stopped.", flush=True)
        server = http.server.ThreadingHTTPServer((address, TIER_BACKEND_PORT), Tiers)
        server.serve_forever()
    except (KeyboardInterrupt, SystemExit):
        pass
    finally:
        if server is not None:
            server.server_close()
        if not IN_ACTIONS:
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
            for name, addresses in tiers.items():
                if addresses is not None:
                    make(f"{name}-down")


def parse_tiers(payload):
    """Validate the JSON payload returned by a tier backend."""
    if not isinstance(payload, dict):
        raise TypeError("tier payload must be a JSON object")
    parsed = {}
    for name, addresses in payload.items():
        if not isinstance(name, str):
            raise TypeError("tier name must be a string")
        if addresses is None:
            parsed[name] = None
            continue
        if not isinstance(addresses, dict):
            raise TypeError(f"tier {name} addresses must be an object or null")
        clean = {}
        for variable, port in addresses.items():
            if (
                not isinstance(variable, str)
                or not TIER_ADDRESS_VAR.match(variable)
                or type(port) is not int
                or not (1 <= port <= 65535)
            ):
                raise ValueError(f"invalid address entry for {name}: {variable!r}={port!r}")
            clean[variable] = port
        parsed[name] = clean
    return parsed


def attach(host):
    """The emulator tiers of the tier backend `host`, as {tier: {variable: 'host:port'} or None if `up` failed}.

    Empty if the tier backend served nothing in time.
    """
    if not shutil.which("tailscale"):
        sys.exit("--tier-backend needs the tailscale CLI")
    print(f"Waiting for the tier backend {host}", flush=True)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    deadline = time.monotonic() + TIER_BACKEND_WAIT
    last_error = None
    while True:
        try:
            lookup = ["tailscale", "ip", "-4", host]
            address = subprocess.run(lookup, check=True, capture_output=True, text=True, timeout=30).stdout.split()[0]
            with opener.open(f"http://{address}:{TIER_BACKEND_PORT}/", timeout=30) as response:
                tiers = parse_tiers(json.load(response))
            break
        except (
            subprocess.SubprocessError,
            IndexError,
            OSError,
            TypeError,
            ValueError,
            http.client.HTTPException,
        ) as exc:
            if isinstance(exc, subprocess.CalledProcessError) and exc.stderr:
                last_error = f"{exc}: {exc.stderr.strip()}"
            else:
                last_error = exc
            if time.monotonic() > deadline:
                print(
                    f"The tier backend {host} served no tiers within {TIER_BACKEND_WAIT // 60} minutes ({last_error}).",
                    flush=True,
                )
                return {}
            time.sleep(15)

    def needs_loopback(name):
        directory = os.path.join(render_config.SERVICES_DIR, name)
        for path in (render_config.config_path(name), os.path.join(directory, "client.env")):
            if os.path.exists(path):
                with open(path, encoding="utf-8") as handle:
                    if any(TIER_ADDRESS_VAR.match(var) for var in render_config.PLACEHOLDER.findall(handle.read())):
                        return True
        return False

    loopback = {name: needs_loopback(name) for name in tiers}
    ports = {port for name, addresses in tiers.items() if addresses and loopback[name] for port in addresses.values()}
    local = forward("127.0.0.1", address, dict.fromkeys(ports, 0)) if ports else {}
    path = ping_summary(host)
    suffix = f" ({path})" if path else ""
    print(f"The tier backend {host} serves {len(tiers)} tiers{suffix}.", flush=True)
    return {
        name: (
            None
            if addresses is None
            else {
                variable: f"127.0.0.1:{local[port]}" if loopback[name] else f"{address}:{port}"
                for variable, port in addresses.items()
            }
        )
        for name, addresses in tiers.items()
    }


def run_tier(service, tiers, log=None):
    """One of: passed, skipped (a cloud tier without credentials), failed (<step>).

    `tiers` holds the tiers of a tier backend, or None to start each emulator tier here.
    `log` is as for `make`.
    """
    name = service["name"]
    if service["kind"] != "emulator":
        if not make(f"test-common-{name}"):
            return "failed (tests)"
        return "skipped" if render_config.missing_credentials(name) else "passed"
    if tiers is not None:
        if name not in tiers:
            return "failed (no tier backend)"
        addresses = tiers[name]
        if addresses is None:
            message = f"The tier backend did not start {name}. Its job log has the `make {name}-up` output.\n"
            if log is not None:
                log.append(message)
            else:
                print(message, end="", flush=True)
            return "failed (up)"
        path = f"{TIER_ADDRESSES_DIR}/{name}"
        os.makedirs(os.path.join(render_config.REPO_ROOT, TIER_ADDRESSES_DIR), exist_ok=True)
        with open(os.path.join(render_config.REPO_ROOT, path), "w", encoding="utf-8", newline="\n") as handle:
            handle.writelines(f"export {variable}={endpoint}\n" for variable, endpoint in addresses.items())
        return "passed" if make(f"test-common-{name}", f"TIER_ADDRESSES=cat {path}", log=log) else "failed (tests)"
    result = "passed"
    for step, target in (
        ("up", f"{name}-up"),
        ("tests", f"test-common-{name}"),
    ):
        if not make(target):
            result = f"failed ({step})"
            break
    make(f"{name}-down")
    return result


def group(title):
    if IN_ACTIONS:
        print(f"::group::{title}", flush=True)
    else:
        print(f"\n== {title}", flush=True)


def endgroup():
    if IN_ACTIONS:
        print("::endgroup::", flush=True)


def cell(result):
    icon = "✅" if result == "passed" else "❌" if result.startswith("failed") else "⏭️"
    return f"{icon} {result}"


def summary(folder, targets):
    """A Markdown table of the result files `<folder>/<target>.json`: one row per service, one column per target."""
    results, kinds = {}, {}
    for target in targets:
        path = os.path.join(folder, f"{target}.json")
        if os.path.exists(path):
            with open(path, encoding="utf-8") as handle:
                rows = json.load(handle)
            if rows:
                results[target] = {row["name"]: row["result"] for row in rows}
                kinds.update({row["name"]: row["kind"] for row in rows})
    lines = ["### SQL test tiers", ""]
    if not kinds:
        return "\n".join(lines + ["No target job ran the tiers."]) + "\n"
    lines.append("| Service | Kind | " + " | ".join(f"`{target}`" for target in targets) + " |")
    lines.append("| --- " * (len(targets) + 2) + "|")
    order = list(KINDS)
    for name, service_kind in sorted(kinds.items(), key=lambda row: (order.index(row[1]), row[0])):
        cells = [cell(results[t].get(name, "not run")) if t in results else "⏭️ not run (no results)" for t in targets]
        lines.append(f"| `{name}` | {service_kind} | " + " | ".join(cells) + " |")
    return "\n".join(lines) + "\n"


def main():
    raw = argparse.RawDescriptionHelpFormatter
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=raw)
    parser.add_argument("--have-secrets", choices=["true", "false"], default="true")
    parser.add_argument("--have-containers", choices=["true", "false"], default="true")
    parser.add_argument("--tier-backend", metavar="HOST", help="run the emulator tiers on this tier backend")
    parser.add_argument("--results", metavar="FILE", help="write the result of each tier to FILE as JSON")
    parser.add_argument("--serve", metavar="ADDRESS", help="be a tier backend on ADDRESS")
    parser.add_argument("--summary", metavar="DIR", help="print the table of the result files in DIR")
    parser.add_argument(
        "names", nargs="*", help="run only these services (default: the whole plan); the targets with --summary"
    )
    args = parser.parse_args()

    if args.serve is not None:
        if not args.serve:
            sys.exit("--serve requires an address")
        serve(args.serve)
        return 0
    if args.summary is not None:
        if not args.summary:
            sys.exit("--summary requires a directory")
        print(summary(args.summary, args.names), end="")
        return 0

    have_containers = args.have_containers == "true" or bool(args.tier_backend)
    services, dropped = plan(args.have_secrets == "true", have_containers)
    if args.names:
        unknown = sorted(set(args.names) - {s["name"] for s in services + dropped})
        if unknown:
            sys.exit(f"unknown service(s): {' '.join(unknown)}")
        services = [s for s in services if s["name"] in args.names]
        dropped = [s for s in dropped if s["name"] in args.names]

    kinds = KINDS
    if args.tier_backend:
        kinds = {**KINDS, "emulator": f"docker compose on the tier backend {args.tier_backend}"}
    print("Test tiers")
    print(table(services, dropped, kinds), flush=True)

    tiers = None
    if args.tier_backend and any(s["kind"] == "emulator" for s in services):
        tiers = attach(args.tier_backend)

    wall_start = time.monotonic()

    def run(service, log=None):
        started = utc_now()
        start = time.monotonic()
        result = run_tier(service, tiers, log)
        return service, result, time.monotonic() - start, started, utc_now()

    def finish(entry, output=None):
        service, result, seconds, started, ended = entry
        if output is not None:
            group(f"{service['name']} ({service['kind']}: {service['backend']})")
            print(output, end="" if not output or output.endswith("\n") else "\n", flush=True)
        endgroup()
        print(f"{service['name']}: {result} in {format_duration(seconds)} ({started} -> {ended})", flush=True)
        if result.startswith("failed") and IN_ACTIONS:
            print(f"::error title=SQL tier {service['name']}::{service['name']} {result}", flush=True)

    remote = [s for s in services if tiers is not None and s["kind"] == "emulator"]
    if remote:
        # Pre-create the root so parallel `unittest` processes do not race creating or reclaiming it.
        os.makedirs(os.path.join(render_config.REPO_ROOT, "duckdb_unittest_tempdir"), exist_ok=True)
        names = ", ".join(s["name"] for s in remote)
        print(f"[{utc_now()}] Running {len(remote)} emulator tiers in parallel: {names}", flush=True)
    logs = {s["name"]: [] for s in remote}
    by_name = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(len(remote), 1)) as pool:
        running = {pool.submit(run, s, logs[s["name"]]): s for s in remote}
        for service in services:
            if service["kind"] == "local":
                group(f"{service['name']} ({service['kind']}: {service['backend']})")
                entry = run(service)
                by_name[service["name"]] = entry
                finish(entry)
        for future in concurrent.futures.as_completed(running):
            service = running[future]
            entry = future.result()
            by_name[service["name"]] = entry
            finish(entry, "".join(logs[service["name"]]))
        for service in services:
            if service["name"] not in by_name:
                group(f"{service['name']} ({service['kind']}: {service['backend']})")
                entry = run(service)
                by_name[service["name"]] = entry
                finish(entry)
    results = [by_name[s["name"]] for s in services]

    width = max((len(s["name"]) for s in services), default=0)
    print(f"\nResults (total wall time: {format_duration(time.monotonic() - wall_start)})")
    for service, result, seconds, started, ended in results:
        dur = format_duration(seconds)
        print(f"  {service['name']:<{width}}  {service['kind']:<8}  {result:<15}  {dur:>6}  ({started} -> {ended})")
    failures = [service["name"] for service, result, *_ in results if result.startswith("failed")]
    counts = {r: sum(1 for _, result, *_ in results if result == r) for r in ("passed", "skipped")}
    line = f"{counts['passed']} passed, {counts['skipped']} skipped, {len(failures)} failed"
    print(line + (f": {' '.join(failures)}" if failures else ""))

    if args.results:
        rows = [{"name": s["name"], "kind": s["kind"], "result": result} for s, result, *_ in results]
        rows += [{"name": s["name"], "kind": s["kind"], "result": f"not run ({s['not_run']})"} for s in dropped]
        os.makedirs(os.path.dirname(os.path.abspath(args.results)), exist_ok=True)
        with open(args.results, "w", encoding="utf-8") as handle:
            json.dump(rows, handle, indent=1)

    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
