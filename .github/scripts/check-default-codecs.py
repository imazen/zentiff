#!/usr/bin/env python3
"""Check crate-level unsafe prohibitions and the locked default support tree."""

import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CODECS = {"zentiff", "zenflate", "zenjpeg", "zenyuv", "weezl"}
# These crates implement the SIMD support used by the Zen codec backends.
SIMD = {"archmage", "magetypes"}


def cargo(*args):
    return subprocess.check_output(["cargo", *args], cwd=ROOT, text=True)


def main():
    tree = cargo(
        "tree", "--locked", "--edges", "normal", "--target", "all",
        "--prefix", "none", "--format", "{p}|{f}",
    )
    versions = {}
    for line in tree.splitlines():
        package, features = line.split("|", 1)
        name, version, *_ = package.split()
        versions.setdefault(name, set()).add(version.removeprefix("v"))
        if name == "zenflate" and "unchecked" in features.split(","):
            raise SystemExit("zenflate's unchecked feature is enabled in the default tree")

    missing = (CODECS | SIMD) - versions.keys()
    if missing:
        raise SystemExit(f"Missing default codec or SIMD dependency: {', '.join(sorted(missing))}")

    expected = set((ROOT / ".github/default-codec-support.txt").read_text().splitlines())
    actual = {
        f"{name} {version}"
        for name, releases in versions.items()
        if name not in CODECS | SIMD
        for version in releases
    }
    if actual != expected:
        additions = "\n".join(sorted(actual - expected))
        removals = "\n".join(sorted(expected - actual))
        raise SystemExit(f"Review changes to the default support tree.\nAdded:\n{additions}\nRemoved:\n{removals}")

    metadata = json.loads(cargo("metadata", "--locked", "--format-version", "1"))
    for package in metadata["packages"]:
        name = package["name"]
        if name not in CODECS or package["version"] not in versions[name]:
            continue
        root = next(Path(t["src_path"]) for t in package["targets"] if "lib" in t["kind"])
        if not re.search(r"^\s*#!\[forbid\(\s*unsafe_code\s*\)\]", root.read_text(), re.M):
            raise SystemExit(f"{name} {package['version']} lacks a crate-level forbid(unsafe_code)")
    print(f"Checked {len(CODECS)} codec crates and {len(actual)} support packages.")


if __name__ == "__main__":
    main()
