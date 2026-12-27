#!/usr/bin/env python3
"""Fail when a lockfile change adds a version published less than seven
days ago, or a yanked one.

Dependabot's `cooldown` only filters the version its update checker
selects for a named dependency. For cargo, the lockfile is then rebuilt
with `cargo update -p <name>` (dependabot-core
cargo/lib/dependabot/cargo/file_updater/lockfile_updater.rb), which
re-resolves the whole subtree to the newest compatible versions with no
age gate at all: indirect packages arrive hours old, and even the named
package can land on a newer version than the one the pull request title
names. npm does not have this hole: its file updater passes a
release-age gate to the package manager for the transitive tree
(npm_and_yarn/lib/dependabot/npm_and_yarn/file_updater.rb). No
dependabot.yml setting closes the cargo hole: `cooldown` include/exclude
match dependency names only, and there is no indirect-dependency switch.

This check compares each lockfile the pull request changes against the
merge base and looks only at versions added or changed, indirect
packages included. Publish dates come from the crates.io sparse index
(one request per crate; each entry carries `pubtime` and `yanked`) and
from the npm registry packument (`time` per version). Requests are paced
to about one a second with a generic User-Agent. A date that cannot be
read after three tries fails the check: guessing old would defeat it.

An urgent security fix can pass by adding one line to
.github/lockfile-age-exceptions.txt naming the ecosystem, package,
exact version and a reason. Dependabot only ever writes manifests and
lockfiles, so it cannot add to that file by itself; the line is part of
the pull request diff, where a reviewer sees it.

Inputs (git mode, what the workflow uses):
  --base-ref REF   merge base of the pull request (origin/<base>)
  --head-ref REF   the pull request head (HEAD)
Directory mode (--base-dir/--head-dir) reads lockfiles from disk and is
for tests. --fixtures FILE (JSON recorded answers, tests only) replaces
the network. --now ISO overrides the current time (tests).
"""

import argparse
import json
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

MIN_AGE_SECONDS = 7 * 24 * 60 * 60
MAX_ATTEMPTS = 3
MIN_INTERVAL_SECONDS = 1.0  # crates.io's limit, about one request a second
NPM_INTERVAL_SECONDS = 0.2  # the npm registry has no such limit
USER_AGENT = "lockfile-age-check"
EXCEPTIONS_FILE = ".github/lockfile-age-exceptions.txt"
LOCKFILES = ("Cargo.lock", "app/src-tauri/Cargo.lock", "app/package-lock.json")


def parse_time(text):
    return datetime.fromisoformat(text.replace("Z", "+00:00"))


def format_age(seconds):
    if seconds >= 24 * 60 * 60:
        return f"{seconds / 86400:.1f} days"
    return f"{seconds / 3600:.1f} hours"


# --- parsing lockfiles -------------------------------------------------

def cargo_packages(text):
    """(name, version) pairs for registry packages in a Cargo.lock.

    Cargo.lock entries are plain `key = "value"` lines under each
    [[package]] heading, so read them directly instead of depending on
    tomllib (Python 3.11+)."""
    found = set()
    current = {}
    def flush():
        # Path/workspace packages have no source and no registry publish date.
        if current.get("name") and current.get("version") \
                and str(current.get("source", "")).startswith("registry+"):
            found.add((current["name"], current["version"]))
    for line in text.splitlines():
        line = line.strip()
        if line == "[[package]]":
            flush()
            current = {}
        elif "=" in line:
            key, _, value = line.partition("=")
            current[key.strip()] = value.strip().strip('"')
    flush()
    return found


def npm_packages(text):
    """(name, version) pairs in a package-lock.json."""
    found = set()
    for key, entry in json.loads(text).get("packages", {}).items():
        if not key.startswith("node_modules/"):
            continue
        name = key[len("node_modules/"):].split("node_modules/")[-1]
        if entry.get("version"):
            found.add((name, entry["version"]))
    return found


PARSERS = {
    "Cargo.lock": ("cargo", cargo_packages),
    "app/src-tauri/Cargo.lock": ("cargo", cargo_packages),
    "app/package-lock.json": ("npm", npm_packages),
}


def changed_versions(base_text, head_text, path):
    _, parse = PARSERS[path]
    head = parse(head_text)
    base = parse(base_text) if base_text else set()
    return sorted(head - base)


# --- exceptions ----------------------------------------------------------

def parse_exceptions(text):
    """Set of (ecosystem, name, version) with a non-empty reason."""
    allowed = set()
    if not text:
        return allowed
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 3)
        if len(parts) == 4 and parts[0] in ("cargo", "npm") and parts[3].strip():
            allowed.add((parts[0], parts[1], parts[2]))
    return allowed


# --- registry lookups ----------------------------------------------------

def sparse_index_url(name):
    name = name.lower()
    if len(name) == 1:
        return f"https://index.crates.io/1/{name}"
    if len(name) == 2:
        return f"https://index.crates.io/2/{name}"
    if len(name) == 3:
        return f"https://index.crates.io/3/{name[0]}/{name}"
    return f"https://index.crates.io/{name[:2]}/{name[2:4]}/{name}"


class LookupError(Exception):
    pass


class Registry:
    """One request per package, paced, retried. `fixtures` (tests) maps
    "cargo:<name>" to {version: {"pubtime": ..., "yanked": bool}} and
    "npm:<name>" to {version: "<iso time>"}."""

    def __init__(self, fixtures=None):
        self._fixtures = fixtures
        self._cache = {}
        self._last_request = 0.0

    def _get(self, url, interval):
        wait = interval - (time.monotonic() - self._last_request)
        if wait > 0:
            time.sleep(wait)
        self._last_request = time.monotonic()
        request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        with urllib.request.urlopen(request, timeout=20) as response:
            return response.read().decode()

    def _fetch_json(self, url, interval=MIN_INTERVAL_SECONDS):
        error = None
        for attempt in range(1, MAX_ATTEMPTS + 1):
            try:
                return self._get(url, interval)
            except (urllib.error.URLError, OSError, TimeoutError) as exc:
                error = exc
                if attempt < MAX_ATTEMPTS:
                    time.sleep(interval)
        raise LookupError(f"could not read {url} after {MAX_ATTEMPTS} tries: {error}")

    def crate(self, name, version):
        """(pubtime, yanked) for a crate version, from one index request."""
        if ("cargo", name) in self._cache:
            data = self._cache[("cargo", name)]
        elif self._fixtures is not None:
            data = self._fixtures.get(f"cargo:{name}")
            if data is None:
                raise LookupError(f"no recorded answer for cargo:{name} in fixtures")
            self._cache[("cargo", name)] = data
        else:
            data = {}
            for line in self._fetch_json(sparse_index_url(name)).splitlines():
                if line.strip():
                    entry = json.loads(line)
                    data[entry["vers"]] = (entry.get("pubtime"), bool(entry.get("yanked")))
            self._cache[("cargo", name)] = data
        if version not in data:
            raise LookupError(f"crates.io index has no {name} {version}")
        entry = data[version]
        if isinstance(entry, dict):  # recorded answers use the index's keys
            entry = (entry.get("pubtime"), bool(entry.get("yanked")))
        pubtime, yanked = entry
        if not pubtime:
            raise LookupError(f"crates.io index has no publish date for {name} {version}")
        return parse_time(pubtime), yanked

    def npm_version(self, name, version):
        # Keyed by ecosystem as well as name: the same name can exist in
        # both registries (e.g. `uuid`), with different versions.
        if ("npm", name) in self._cache:
            times = self._cache[("npm", name)]
        elif self._fixtures is not None:
            times = self._fixtures.get(f"npm:{name}")
            if times is None:
                raise LookupError(f"no recorded answer for npm:{name} in fixtures")
            self._cache[("npm", name)] = times
        else:
            url = "https://registry.npmjs.org/" + urllib.parse.quote(name, safe="")
            times = json.loads(self._fetch_json(url, NPM_INTERVAL_SECONDS)).get("time", {})
            self._cache[("npm", name)] = times
        if version not in times:
            raise LookupError(f"npm registry has no publish date for {name} {version}")
        return parse_time(times[version])


# --- check -----------------------------------------------------------------

def check(changes, registry, exceptions, now):
    """changes: [(path, [(name, version), ...])]. Returns (problems, lines)."""
    problems = []
    lines = []
    for path, versions in changes:
        ecosystem = PARSERS[path][0]
        for name, version in versions:
            key = (ecosystem, name, version)
            if key in exceptions:
                lines.append(f"ok: {path}: {name} {version} excepted (see {EXCEPTIONS_FILE})")
                continue
            try:
                if ecosystem == "cargo":
                    published, yanked = registry.crate(name, version)
                else:
                    published = registry.npm_version(name, version)
                    yanked = False
            except LookupError as exc:
                problems.append(f"FAIL: {path}: {name} {version}: {exc}")
                continue
            age = (now - published).total_seconds()
            if yanked:
                problems.append(
                    f"FAIL: {path}: {name} {version}: yanked (published {published.isoformat()}, "
                    f"age {format_age(age)}); yanked versions are never accepted")
                continue
            if age < MIN_AGE_SECONDS:
                old_enough_at = datetime.fromtimestamp(
                    published.timestamp() + MIN_AGE_SECONDS, tz=timezone.utc)
                problems.append(
                    f"FAIL: {path}: {name} {version}: published {published.isoformat()}, "
                    f"age {format_age(age)} (< 7 days); old enough from "
                    f"{old_enough_at.isoformat()}, or add an exception to {EXCEPTIONS_FILE}")
            else:
                lines.append(
                    f"ok: {path}: {name} {version}: published {published.isoformat()}, "
                    f"age {format_age(age)} (>= 7 days, old enough)")
    return problems, lines


def git_show(ref, path):
    result = subprocess.run(
        ["git", "show", f"{ref}:{path}"], capture_output=True, text=True)
    if result.returncode != 0:
        if result.stderr.startswith("fatal: path") or "does not exist" in result.stderr:
            return ""
        raise SystemExit(f"git show {ref}:{path} failed: {result.stderr.strip()}")
    return result.stdout


def collect_changes(args):
    changes = []
    if args.base_dir or args.head_dir:
        for path in LOCKFILES:
            head_file = Path(args.head_dir or ".") / path
            if not head_file.exists():
                continue
            base_file = Path(args.base_dir or ".") / path
            base_text = base_file.read_text() if base_file.exists() else ""
            added = changed_versions(base_text, head_file.read_text(), path)
            if added:
                changes.append((path, added))
        return changes
    base = subprocess.run(
        ["git", "merge-base", args.base_ref, args.head_ref],
        capture_output=True, text=True, check=True).stdout.strip()
    for path in LOCKFILES:
        added = changed_versions(git_show(base, path), git_show(args.head_ref, path), path)
        if added:
            changes.append((path, added))
    return changes


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-ref", default="origin/main")
    parser.add_argument("--head-ref", default="HEAD")
    parser.add_argument("--base-dir")
    parser.add_argument("--head-dir")
    parser.add_argument("--exceptions", default=EXCEPTIONS_FILE)
    parser.add_argument("--fixtures", help="JSON recorded answers (tests only)")
    parser.add_argument("--now", help="ISO timestamp used as now (tests only)")
    args = parser.parse_args(argv)

    try:
        exceptions_text = Path(args.exceptions).read_text()
    except FileNotFoundError:
        exceptions_text = ""
    fixtures = json.loads(Path(args.fixtures).read_text()) if args.fixtures else None
    now = parse_time(args.now) if args.now else datetime.now(timezone.utc)

    changes = collect_changes(args)
    if not changes:
        print("ok: no lockfile version was added or changed")
        return 0
    problems, lines = check(changes, Registry(fixtures), parse_exceptions(exceptions_text), now)
    for line in lines:
        print(line)
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        print(f"FAIL: {len(problems)} lockfile version(s) are too young, yanked, or unreadable",
              file=sys.stderr)
        return 1
    print("ok: every added or changed lockfile version is at least 7 days old and not yanked")
    return 0


if __name__ == "__main__":
    sys.exit(main())
