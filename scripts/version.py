#!/usr/bin/env python3
"""Print the version from Git tags reachable from the current commit."""

import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PATTERN = re.compile(
    r"v?(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
)


def normalize(version):
    return version[1:] if version.startswith("v") else version


def key(version):
    match = PATTERN.fullmatch(version)
    major, minor, patch = (int(match.group(i)) for i in (1, 2, 3))
    prerelease = match.group(4)
    parts = []
    if prerelease:
        for part in prerelease.split("."):
            parts.append((0, int(part), "") if part.isdigit() else (1, 0, part))
    return major, minor, patch, prerelease is None, parts


def tags(*args):
    try:
        result = subprocess.run(
            ["git", "-C", str(ROOT), "tag", "--list", *args],
            text=True, capture_output=True,
        )
    except OSError:
        return []
    if result.returncode:
        return []
    return [normalize(t) for t in result.stdout.splitlines() if PATTERN.fullmatch(t)]


def git_version():
    exact = tags("--points-at", "HEAD")
    stable_exact = [t for t in exact if "-" not in t]
    if stable_exact:
        return max(stable_exact, key=key)
    stable = [t for t in tags("--merged", "HEAD") if "-" not in t]
    if exact:
        candidate = max(exact, key=key)
        if not stable or key(candidate) > key(max(stable, key=key)):
            return candidate
    if stable:
        return max(stable, key=key)
    return None


if __name__ == "__main__":
    version = git_version()
    if version:
        print(version)
