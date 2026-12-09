#!/usr/bin/env python3
"""Run every SQL test tier, the way CI does.

Each directory `test/services/<svc>/` with a config is a tier of one kind:

  local     config.json only: make test-common-<svc>
  emulator  docker-compose.yml: make <svc>-up, test-common-<svc>, then always
            <svc>-down, so that the next tier can use the same ports
  cloud     config.template.json: make test-common-<svc>, which skips without
            credentials (see render_config.py)

The plan prints first. Every tier runs, also after a failure, and then one
result line prints per tier. Under GitHub Actions the results also go to the
job summary. The exit code is 1 if a tier failed.

Usage:
  run_tiers.py [--have-secrets true|false] [service ...]
"""

import argparse
import json
import os
import re
import subprocess
import sys
import time

import render_config

IN_ACTIONS = os.environ.get("GITHUB_ACTIONS") == "true"
KINDS = {
    "local": "nothing to start",
    "emulator": "docker compose",
    "cloud": "real account",
}
DESCRIPTION_BACKEND = re.compile(r"\(([^()]*)\)\s*$")


def backend(config):
    """The "(...)" that ends a config's description, up to any "; note"."""
    with open(config, encoding="utf-8") as handle:
        match = DESCRIPTION_BACKEND.search(json.load(handle).get("description", ""))
    return match.group(1).split(";")[0].strip() if match else ""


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


def plan(have_secrets):
    """(services to run, cloud services dropped for lack of secrets), in plan order."""
    services = discover()
    if have_secrets:
        return services, []
    return [s for s in services if s["kind"] != "cloud"], [s for s in services if s["kind"] == "cloud"]


def table(services, dropped):
    width = max((len(s["name"]) for s in services + dropped), default=0)
    lines = []
    for name, needs in KINDS.items():
        group = [s for s in services if s["kind"] == name]
        if group:
            lines.append(f"{name} ({needs}): {len(group)}")
            lines.extend(f"  {s['name']:<{width}}  {s['backend']}".rstrip() for s in group)
    if dropped:
        lines.append(f"not run (no secrets in this run): {len(dropped)}")
        lines.extend(f"  {s['name']:<{width}}  {s['backend']}".rstrip() for s in dropped)
    return "\n".join(lines)


def make(target):
    print(f"$ make {target}", flush=True)
    return subprocess.run(["make", target], check=False, cwd=render_config.REPO_ROOT).returncode == 0


def run_tier(service):
    """One of: passed, skipped (a cloud tier without credentials), failed (<step>)."""
    name = service["name"]
    if service["kind"] != "emulator":
        if not make(f"test-common-{name}"):
            return "failed (tests)"
        return "skipped" if render_config.missing_credentials(name) else "passed"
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


ICONS = {"passed": "✅", "skipped": "⏭️"}


def summary(results, dropped):
    lines = [
        "### SQL test tiers",
        "",
        "| Service | Kind | Backend | Result | Time |",
        "| --- | --- | --- | --- | --- |",
    ]
    for service, result, seconds in results:
        cells = [f"`{service['name']}`", service["kind"], service["backend"]]
        cells += [f"{ICONS.get(result, '❌')} {result}", f"{seconds:.0f}s"]
        lines.append("| " + " | ".join(cells) + " |")
    for service in dropped:
        cells = [f"`{service['name']}`", service["kind"], service["backend"]]
        cells += ["⏭️ not run (no secrets)", ""]
        lines.append("| " + " | ".join(cells) + " |")
    return "\n".join(lines) + "\n"


def main():
    raw = argparse.RawDescriptionHelpFormatter
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=raw)
    parser.add_argument("--have-secrets", choices=["true", "false"], default="true")
    parser.add_argument("services", nargs="*", help="run only these (default: the whole plan)")
    args = parser.parse_args()

    services, dropped = plan(args.have_secrets == "true")
    if args.services:
        unknown = sorted(set(args.services) - {s["name"] for s in services + dropped})
        if unknown:
            sys.exit(f"unknown service(s): {' '.join(unknown)}")
        services = [s for s in services if s["name"] in args.services]
        dropped = [s for s in dropped if s["name"] in args.services]

    print("Test tiers")
    print(table(services, dropped), flush=True)

    results = []
    for service in services:
        group(f"{service['name']} ({service['kind']}: {service['backend']})")
        start = time.monotonic()
        result = run_tier(service)
        results.append((service, result, time.monotonic() - start))
        endgroup()
        if result.startswith("failed") and IN_ACTIONS:
            print(f"::error title=SQL tier {service['name']}::{service['name']} {result}", flush=True)

    width = max((len(s["name"]) for s in services), default=0)
    print("\nResults")
    for service, result, seconds in results:
        print(f"  {service['name']:<{width}}  {service['kind']:<8}  {result:<15}  {seconds:4.0f}s")
    failures = [service["name"] for service, result, _ in results if result.startswith("failed")]
    counts = {r: sum(1 for _, result, _ in results if result == r) for r in ("passed", "skipped")}
    line = f"{counts['passed']} passed, {counts['skipped']} skipped, {len(failures)} failed"
    print(line + (f": {' '.join(failures)}" if failures else ""))

    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as handle:
            handle.write(summary(results, dropped))

    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
