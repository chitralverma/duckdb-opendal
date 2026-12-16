#!/usr/bin/env python3
"""Generate `THIRD_PARTY_NOTICES.txt` from `opendal/Cargo.lock` and `duckdb/`."""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ABOUT_TOML = ROOT / "opendal" / "about.toml"
ABOUT_HBS = ROOT / "opendal" / "about.hbs"
MANIFEST = ROOT / "opendal" / "Cargo.toml"
DUCKDB_DIR = ROOT / "duckdb"
SEP, SUBSEP = "=" * 80, "-" * 80
DUCKDB_LIC_RE = re.compile(r"^(licen[cs]e|copying|notice)", re.IGNORECASE)
NOTICE_NAMES = {"notice", "notice.txt", "notice.md", "license-third-party", "acknowledgements.md"}


def read_duckdb_version():
    if override := os.environ.get("DUCKDB_VERSION", "").strip():
        return override
    git = ["git", "-C", str(DUCKDB_DIR)]
    tag = subprocess.run(
        [*git, "describe", "--tags", "--exact-match", "HEAD"], capture_output=True, text=True, check=False
    )
    if tag.returncode == 0 and tag.stdout.strip():
        return tag.stdout.strip()
    return f"commit {subprocess.check_output([*git, 'rev-parse', '--short=8', 'HEAD'], text=True).strip()}"


def load_duckdb_notices():
    root_lic = DUCKDB_DIR / "LICENSE"
    if not root_lic.is_file() or root_lic.stat().st_size == 0:
        raise FileNotFoundError(f"missing or empty DuckDB licence file: {root_lic}")

    tp_files = sorted(
        p
        for d in (DUCKDB_DIR / "third_party").iterdir()
        if d.is_dir()
        for p in d.iterdir()
        if p.is_file() and DUCKDB_LIC_RE.match(p.name)
    )
    if not tp_files:
        raise FileNotFoundError(f"no licence files found under {DUCKDB_DIR / 'third_party'}")

    src_files = sorted(p for p in (DUCKDB_DIR / "src").rglob("*") if p.is_file() and DUCKDB_LIC_RE.match(p.name))
    sections = []
    for fp in [root_lic, *tp_files, *src_files]:
        text = fp.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").replace("\r", "\n").strip()
        if not text:
            raise ValueError(f"empty DuckDB licence file: {fp}")
        sections.append(f"File: duckdb/{fp.relative_to(DUCKDB_DIR).as_posix()}\n{SUBSEP}\n{text}")
    return len(sections), "\n\n".join(sections)


def run_cargo_about(cargo_about_bin, offline):
    if (candidate := Path(cargo_about_bin)).is_file():
        cargo_about_bin = str(candidate.resolve())
    elif not shutil.which(cargo_about_bin):
        raise FileNotFoundError(f"`{cargo_about_bin}` not found; install cargo-about or pass --cargo-about")

    if not offline:
        subprocess.run(["cargo", "fetch", "--locked", "--manifest-path", str(MANIFEST)], cwd=ROOT, check=True)

    cmd = [cargo_about_bin, "-L", "warn", "generate", "--fail", "--locked", "--offline"]
    cmd += ["-c", str(ABOUT_TOML), "-m", str(MANIFEST), str(ABOUT_HBS)]
    proc = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True, check=False)
    # cargo-about 0.9.3 logs failed clarification checksums and unused crate configs as warnings with exit 0.
    if proc.returncode != 0 or proc.stderr.strip():
        sys.stderr.write(proc.stderr)
        if proc.returncode != 0 and proc.stdout:
            sys.stderr.write(proc.stdout)
        raise RuntimeError(f"cargo-about failed (exit {proc.returncode})")
    return proc.stdout.strip()


def collect_crate_notices(rust_text):
    """Collect NOTICE / LICENSE-THIRD-PARTY / ACKNOWLEDGEMENTS.md files omitted by cargo-about 0.9.3."""
    pat = r"(?m)^Licence: [^\n]+\nUsed by:\n((?:  - [^\n]+\n)+)-{80}$"
    crates = {tuple(x[4:].rsplit(" ", 1)) for blk in re.findall(pat, rust_text) for x in blk.splitlines()}
    if not crates:
        raise ValueError("no Rust crates found in cargo-about output")

    cmd = ["cargo", "metadata", "--locked", "--offline", "--format-version=1", f"--manifest-path={MANIFEST}"]
    meta = json.loads(subprocess.check_output(cmd, cwd=ROOT, text=True))
    meta_dirs = {(p["name"], p["version"]): Path(p["manifest_path"]).parent for p in meta["packages"]}

    by_text = {}
    for key in sorted(crates):
        crate_dir = meta_dirs.get(key)
        if not crate_dir or not crate_dir.is_dir():
            raise FileNotFoundError(f"missing crate directory for {key[0]} {key[1]}")
        for fp in sorted(crate_dir.iterdir(), key=lambda p: p.name):
            if not fp.is_file() or fp.name.lower() not in NOTICE_NAMES:
                continue
            text = fp.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").replace("\r", "\n").strip()
            if text:
                by_text.setdefault((fp.name, text), []).append(key)

    blocks = []
    for (fname, text), owners in sorted(by_text.items(), key=lambda kv: (kv[1][0], kv[0][0])):
        used = "\n".join(f"  - {n} {v}" for n, v in sorted(owners))
        blocks.append(f"File: {fname}\nUsed by:\n{used}\n{SUBSEP}\n{text}")
    return len(crates), len(blocks), "\n\n".join(blocks)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-o", "--output", type=Path, default=ROOT / "build" / "THIRD_PARTY_NOTICES.txt")
    parser.add_argument("--cargo-about", default=os.environ.get("CARGO_ABOUT", "cargo-about"))
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()

    accepted = tomllib.loads(ABOUT_TOML.read_text(encoding="utf-8")).get("accepted") or []
    if not accepted:
        raise ValueError(f"`accepted` list in {ABOUT_TOML} is empty")

    duckdb_ver = read_duckdb_version()
    duckdb_n, duckdb_text = load_duckdb_notices()
    rust_text = run_cargo_about(args.cargo_about, args.offline)
    rust_n, notice_n, extra_text = collect_crate_notices(rust_text)

    parts = [
        f"""THIRD-PARTY SOFTWARE NOTICES AND LICENCES\n{SEP}

duckdb-opendal is licensed under the MIT License (see LICENSE in the repository root).
Release binaries statically link third-party Rust crates, bundled C libraries, and DuckDB ({duckdb_ver}).

Covered: {rust_n} Rust crates, {duckdb_n} DuckDB licence files, {notice_n} crate notice blocks
Allowed Rust licences (opendal/about.toml): {", ".join(accepted)}""",
        f"{SEP}\nPART 1: DUCKDB ({duckdb_ver}) AND THIRD-PARTY LICENCE FILES ({duckdb_n})\n{SEP}\n\n{duckdb_text}",
        f"{SEP}\nPART 2: RUST CRATES AND BUNDLED C LIBRARIES ({rust_n})\n{SEP}\n\n{rust_text}",
    ]
    if extra_text:
        parts.append(f"{SEP}\nPART 3: ADDITIONAL ATTRIBUTION NOTICES ({notice_n})\n{SEP}\n\n{extra_text}")

    content = "\n\n".join(parts) + "\n"
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(content, encoding="utf-8")
    print(
        f"Wrote {args.output} ({len(content.encode())} B): {rust_n} Rust, {duckdb_n} DuckDB files, {notice_n} notices"
    )
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, ValueError, subprocess.CalledProcessError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        sys.exit(1)
