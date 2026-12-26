#!/usr/bin/env python3
"""Print the test config path for one service.

A local or emulator service has `test/services/<name>/config.json`. A cloud
service has `config.template.json` instead, with `${VAR}` placeholders for its
endpoint and credentials. The SQLLogicTest runner reads the environment only
through `env_passthrough`, and a name missing there fails the whole run, so this
script fills the placeholders. When every placeholder is set, it writes
`build/test-configs/<name>.json` with mode `0600`, because it can hold
credentials. If a placeholder of an emulator config is not set, it fails. If a
placeholder of a cloud config is not set, it prints nothing, so the tier skips,
or it fails if `OPENDAL_REQUIRE_CLOUD_TIERS=1`.

`${OPENDAL_BASE_SUFFIX}` is empty when it is not set. A cloud config ends its
base path with it, so that the CI jobs of one run write to different paths.

With `--remove`, it deletes the file that it writes, if the file exists.

Usage:
  render_config.py <service>
  render_config.py --remove <service>
"""

import argparse
import contextlib
import json
import os
import re
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SERVICES_DIR = os.path.join(REPO_ROOT, "test", "services")
RENDERED_DIR = os.path.join(REPO_ROOT, "build", "test-configs")
PLACEHOLDER = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}")
DEFAULTS = {"OPENDAL_BASE_SUFFIX": ""}


def config_path(service):
    """The tracked config of a service: its template if it has one."""
    directory = os.path.join(SERVICES_DIR, service)
    template = os.path.join(directory, "config.template.json")
    return template if os.path.exists(template) else os.path.join(directory, "config.json")


def rendered_path(service):
    return os.path.join(RENDERED_DIR, service + ".json")


def is_template(path):
    return path.endswith(".template.json")


def json_string_content(value):
    return json.dumps(value)[1:-1]


def unset_placeholders(body):
    names = PLACEHOLDER.findall(body)
    return sorted({name for name in names if name not in DEFAULTS and not os.environ.get(name)})


def missing_credentials(service):
    """The env vars that a service's config template needs but are unset ([] if none)."""
    path = config_path(service)
    if not is_template(path):
        return []
    with open(path, encoding="utf-8") as handle:
        return unset_placeholders(handle.read())


def render(service):
    path = config_path(service)
    if not os.path.exists(path):
        sys.exit(f"{service}: no {os.path.relpath(path, REPO_ROOT)}")
    with open(path, encoding="utf-8") as handle:
        body = handle.read()
    if not PLACEHOLDER.search(body):
        return path

    missing = unset_placeholders(body)
    if missing and not is_template(path):
        sys.exit(
            f"{service}: {', '.join(missing)} not set; `make test-common-{service}` sets an address for each port that the tier publishes"
        )
    if missing:
        message = f"{service}: credentials not configured ({', '.join(missing)})"
        if os.environ.get("OPENDAL_REQUIRE_CLOUD_TIERS") == "1":
            sys.exit(f"{message}; refusing to skip because OPENDAL_REQUIRE_CLOUD_TIERS=1")
        print(f"{message}, skipping", file=sys.stderr)
        return None

    environment = {**DEFAULTS, **os.environ}
    rendered = PLACEHOLDER.sub(lambda m: json_string_content(environment[m.group(1)]), body)
    os.makedirs(RENDERED_DIR, exist_ok=True)
    out_path = rendered_path(service)
    fd = os.open(out_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        handle.write(rendered)
    return out_path


def remove(service):
    with contextlib.suppress(FileNotFoundError):
        os.remove(rendered_path(service))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--remove", action="store_true")
    parser.add_argument("service")
    args = parser.parse_args()
    if args.remove:
        remove(args.service)
        return
    path = render(args.service)
    if path:
        print(os.path.relpath(path, REPO_ROOT))


if __name__ == "__main__":
    main()
