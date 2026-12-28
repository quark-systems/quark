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
merge base. It looks only at what the pull request adds or changes:
name and version, plus source and checksum for cargo and resolved and
integrity for npm. Anything new or changed that does not come from
crates.io or registry.npmjs.org fails, as does a checksum or integrity
that changes for the same version, so a change this check cannot judge
never passes silently. Workspace and path packages, npm links and
packages bundled inside another package stay allowed.

Publish dates come from the crates.io sparse index (one request per
crate; each entry carries `pubtime` and `yanked`) and from the npm
registry packument (`time` per version). The sparse index is served as
static files, apart from the crates.io API's one-request-per-second
limit, so index requests run up to four at a time. A date that cannot
be read after three tries fails the check: guessing old would defeat it.

An urgent security fix can pass by adding one line to
.github/lockfile-age-exceptions.txt naming the ecosystem, package,
exact version and a reason. Dependabot only ever writes manifests and
lockfiles, so it cannot add to that file by itself; the line is part of
the pull request diff, where a reviewer sees it. Security updates are
proposed at once, but they still fail this check until someone adds
that line.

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
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

MIN_AGE_SECONDS = 7 * 24 * 60 * 60
MAX_ATTEMPTS = 3
MAX_WORKERS = 4
NPM_INTERVAL_SECONDS = 0.2  # the npm registry has no one-per-second limit
USER_AGENT = "lockfile-age-check"
EXCEPTIONS_FILE = ".github/lockfile-age-exceptions.txt"
LOCKFILES = ("Cargo.lock", "app/src-tauri/Cargo.lock", "app/package-lock.json")
CRATES_IO_SOURCE = "registry+https://github.com/rust-lang/crates.io-index"
NPM_REGISTRY_HOST = "registry.npmjs.org"


def parse_time(text):
    return datetime.fromisoformat(text.replace("Z", "+00:00"))


def format_age(seconds):
    if seconds >= 24 * 60 * 60:
        return f"{seconds / 86400:.1f} days"
    return f"{seconds / 3600:.1f} hours"


# --- parsing lockfiles -------------------------------------------------

def parse_cargo(text):
    """Identity -> entry for a Cargo.lock. Identity is
    (name, version, source): a source move at the same version is a new
    entry, not an unchanged one. Cargo.lock entries are plain
    `key = "value"` lines under each [[package]] heading, so read them
    directly instead of depending on tomllib (Python 3.11+)."""
    entries = {}
    current = {}

    def flush():
        if current.get("name") and current.get("version"):
            entries[(current["name"], current["version"],
                     current.get("source", ""))] = dict(current)

    for line in text.splitlines():
        line = line.strip()
        if line == "[[package]]":
            flush()
            current = {}
        elif "=" in line:
            key, _, value = line.partition("=")
            current[key.strip()] = value.strip().strip('"')
    flush()
    return entries


def parse_npm(text):
    """Lockfile key -> entry for a package-lock.json. The key is the
    installation path (web/node_modules/g,
    node_modules/a/node_modules/b), so occurrences are matched by
    path: deleting one installation is not stripping an integrity
    field from another. The package name is the entry's own `name`
    field when present (an alias entry's real name), else what
    follows the last node_modules/."""
    entries = {}
    if not text.strip():
        return entries
    for key, entry in json.loads(text).get("packages", {}).items():
        if "node_modules/" not in key:
            continue
        if not entry.get("version"):
            continue
        entry = dict(entry)
        entry["name"] = entry.get("name") or key.rsplit("node_modules/", 1)[1]
        entries[key] = entry
    return entries


def npm_identity(entry):
    return (entry["name"], entry["version"], entry.get("resolved", ""))


PARSERS = {
    "Cargo.lock": ("cargo", parse_cargo),
    "app/src-tauri/Cargo.lock": ("cargo", parse_cargo),
    "app/package-lock.json": ("npm", parse_npm),
}


def cargo_items(base_text, head_text, path):
    base, head = parse_cargo(base_text), parse_cargo(head_text)
    items = []
    for identity in sorted(head):
        entry = head[identity]
        name, version, source = identity
        if identity not in base:
            if not source:
                continue  # workspace and path packages: nothing to judge
            if source != CRATES_IO_SOURCE:
                items.append({"path": path, "ecosystem": "cargo", "name": name,
                              "version": version, "kind": "fail",
                              "reason": f"new package {name} {version} comes from "
                                        f"{source}, not crates.io"})
            elif not entry.get("checksum"):
                items.append({"path": path, "ecosystem": "cargo", "name": name,
                              "version": version, "kind": "fail",
                              "reason": f"new package {name} {version} from "
                                        f"crates.io has no checksum"})
            else:
                items.append({"path": path, "ecosystem": "cargo", "name": name,
                              "version": version, "kind": "age"})
        elif not entry.get("checksum") and base[identity].get("checksum"):
            items.append({"path": path, "ecosystem": "cargo", "name": name,
                          "version": version, "kind": "fail",
                          "reason": f"checksum removed for {name} {version} "
                                    f"at the same version"})
        elif entry.get("checksum") and base[identity].get("checksum") \
                and entry["checksum"] != base[identity]["checksum"]:
            items.append({"path": path, "ecosystem": "cargo", "name": name,
                          "version": version, "kind": "fail",
                          "reason": f"checksum changed for {name} {version} "
                                    f"at the same version"})
    return items


def judgeable(entry):
    """Whether one npm occurrence is a registry package to check. A
    link is local by definition. A bundled package is only excused
    when it has no resolved address of its own; with one, it is
    judged like any other occurrence."""
    return not entry.get("link") and not (entry.get("inBundle")
                                          and not entry.get("resolved"))


def npm_fail(path, name, version, reason):
    return {"path": path, "ecosystem": "npm", "name": name,
            "version": version, "kind": "fail", "reason": reason}


def npm_items(base_text, head_text, path):
    if head_text.strip():
        head_data = json.loads(head_text)
        if "packages" not in head_data:
            # lockfileVersion 1 keeps dependencies under `dependencies`
            # only. Treating a missing `packages` map as empty would
            # let every version change through unchecked.
            return [{"path": path, "ecosystem": "npm", "name": "(lockfile)",
                     "version": str(head_data.get("lockfileVersion", "?")),
                     "kind": "fail",
                     "reason": "package-lock.json has no packages map "
                               f"(lockfileVersion {head_data.get('lockfileVersion', '?')}); "
                               "unsupported format, not an empty dependency tree"}]
    base, head = parse_npm(base_text), parse_npm(head_text)
    base_identities = {npm_identity(entry) for entry in base.values()}
    items = []
    new_identities_seen = set()
    for key in sorted(head):
        entry = head[key]
        if not judgeable(entry):
            continue  # local links and bundled packages: nothing to judge
        name, version, resolved = npm_identity(entry)
        before = base.get(key)
        if before is not None and judgeable(before) \
                and before["name"] == name and before["version"] == version:
            # Same installation path and version, whatever the resolved
            # URL now says: compare integrity by itself, and validate
            # a changed resolved URL's origin. An integrity added where
            # there was none is fine; a changed or removed one is not.
            if before.get("integrity") and entry.get("integrity") \
                    and before["integrity"] != entry["integrity"]:
                items.append(npm_fail(path, name, version,
                                      f"integrity changed for {name} {version} "
                                      f"at the same version"))
            elif before.get("integrity") and not entry.get("integrity"):
                items.append(npm_fail(path, name, version,
                                      f"integrity removed for {name} {version} "
                                      f"at the same version"))
            elif before.get("resolved") != resolved:
                parsed = urllib.parse.urlparse(resolved) if resolved else None
                if parsed is None or parsed.scheme != "https" \
                        or parsed.hostname != NPM_REGISTRY_HOST:
                    items.append(npm_fail(path, name, version,
                                          f"{name} {version} now resolves to "
                                          f"{resolved or '(no resolved URL)'}, "
                                          f"not https://{NPM_REGISTRY_HOST}"))
            continue
        if (name, version, resolved) in base_identities:
            # A new installation path for a version already in the
            # lockfile (a hoist): compare its integrity against the
            # base occurrences of the same identity.
            base_integrities = {before["integrity"] for before in base.values()
                                if npm_identity(before) == (name, version, resolved)
                                and judgeable(before) and before.get("integrity")}
            if not entry.get("integrity"):
                items.append(npm_fail(path, name, version,
                                      f"new installation of {name} {version} "
                                      f"has no integrity"))
            elif base_integrities and entry["integrity"] not in base_integrities:
                items.append(npm_fail(path, name, version,
                                      f"integrity changed for {name} {version} "
                                      f"at the same version"))
            continue
        if (name, version, resolved) in new_identities_seen:
            continue  # already judged, with every occurrence, below
        # A new identity, judged once: origin first, then every
        # judgeable occurrence must carry the same integrity.
        new_identities_seen.add((name, version, resolved))
        occurrences = [head[k] for k in head
                       if npm_identity(head[k]) == (name, version, resolved)
                       and judgeable(head[k])]
        parsed = urllib.parse.urlparse(resolved) if resolved else None
        if parsed is None or parsed.scheme != "https" \
                or parsed.hostname != NPM_REGISTRY_HOST:
            items.append(npm_fail(path, name, version,
                                  f"new package {name} {version} resolves to "
                                  f"{resolved or '(no resolved URL)'}, "
                                  f"not https://{NPM_REGISTRY_HOST}"))
        elif any(not occurrence.get("integrity") for occurrence in occurrences):
            items.append(npm_fail(path, name, version,
                                  f"new package {name} {version} from "
                                  f"{NPM_REGISTRY_HOST} has no integrity "
                                  f"on every installation"))
        elif len({occurrence["integrity"] for occurrence in occurrences}) > 1:
            items.append(npm_fail(path, name, version,
                                  f"installations of {name} {version} carry "
                                  f"different integrity values"))
        else:
            items.append({"path": path, "ecosystem": "npm", "name": name,
                          "version": version, "kind": "age"})
    return items


DIFFERS = {
    "Cargo.lock": cargo_items,
    "app/src-tauri/Cargo.lock": cargo_items,
    "app/package-lock.json": npm_items,
}


def changed_items(base_text, head_text, path):
    return DIFFERS[path](base_text, head_text, path)


# --- exceptions ----------------------------------------------------------

def parse_exceptions(text):
    """(ecosystem, name, version) -> reason, for lines with a reason."""
    allowed = {}
    if not text:
        return allowed
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 3)
        if len(parts) == 4 and parts[0] in ("cargo", "npm") and parts[3].strip():
            allowed[(parts[0], parts[1], parts[2])] = parts[3].strip()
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


class PublishDateUnreadable(Exception):
    """A publish date (or yanked flag) could not be read from a registry."""


class Registry:
    """One request per package, retried. `fixtures` (tests) maps
    "cargo:<name>" to {version: {"pubtime": ..., "yanked": bool}} and
    "npm:<name>" to {version: "<iso time>"}. Lookups run up to
    MAX_WORKERS at a time; only the npm registry lookup is paced."""

    def __init__(self, fixtures=None):
        self._fixtures = fixtures
        self._cache = {}
        self._lock = threading.Lock()
        self._last_npm_request = 0.0

    def _get(self, url, pace_seconds):
        if pace_seconds:
            with self._lock:
                wait = pace_seconds - (time.monotonic() - self._last_npm_request)
                if wait > 0:
                    time.sleep(wait)
                self._last_npm_request = time.monotonic()
        request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        with urllib.request.urlopen(request, timeout=20) as response:
            return response.read().decode()

    def _fetch(self, url, pace_seconds=0.0):
        error = None
        for attempt in range(1, MAX_ATTEMPTS + 1):
            try:
                return self._get(url, pace_seconds)
            except (urllib.error.URLError, OSError, TimeoutError) as exc:
                error = exc
                if attempt < MAX_ATTEMPTS:
                    time.sleep(pace_seconds or 0.5)
        raise PublishDateUnreadable(
            f"could not read {url} after {MAX_ATTEMPTS} tries: {error}")

    def crate_versions(self, name):
        """Version -> (pubtime, yanked) for one crate, from one index request."""
        if ("cargo", name) in self._cache:
            return self._cache[("cargo", name)]
        if self._fixtures is not None:
            data = self._fixtures.get(f"cargo:{name}")
            if data is None:
                raise PublishDateUnreadable(f"no recorded answer for cargo:{name} in fixtures")
            self._cache[("cargo", name)] = data
            return data
        data = {}
        for line in self._fetch(sparse_index_url(name)).splitlines():
            if line.strip():
                entry = json.loads(line)
                data[entry["vers"]] = (entry.get("pubtime"), bool(entry.get("yanked")))
        self._cache[("cargo", name)] = data
        return data

    def crate(self, name, version):
        data = self.crate_versions(name)
        if version not in data:
            raise PublishDateUnreadable(f"crates.io index has no {name} {version}")
        entry = data[version]
        if isinstance(entry, dict):  # recorded answers use the index's keys
            entry = (entry.get("pubtime"), bool(entry.get("yanked")))
        pubtime, yanked = entry
        if not pubtime:
            raise PublishDateUnreadable(
                f"crates.io index has no publish date for {name} {version}")
        return parse_time(pubtime), yanked

    def npm_times(self, name):
        if ("npm", name) in self._cache:
            return self._cache[("npm", name)]
        if self._fixtures is not None:
            times = self._fixtures.get(f"npm:{name}")
            if times is None:
                raise PublishDateUnreadable(f"no recorded answer for npm:{name} in fixtures")
            self._cache[("npm", name)] = times
            return times
        url = "https://registry.npmjs.org/" + urllib.parse.quote(name, safe="")
        times = json.loads(self._fetch(url, NPM_INTERVAL_SECONDS)).get("time", {})
        self._cache[("npm", name)] = times
        return times

    def npm_version(self, name, version):
        times = self.npm_times(name)
        if version not in times:
            raise PublishDateUnreadable(f"npm registry has no publish date for {name} {version}")
        return parse_time(times[version])


# --- check -----------------------------------------------------------------

def check(items, registry, exceptions, now):
    """Items from changed_items. Returns (problems, lines). Age lookups
    for distinct packages are fetched in parallel first, so the number
    of packages does not cost one request-time each in sequence."""
    problems, lines = [], []
    # Excepted items still need their registry lookup: an exception
    # excuses only the age, never a yanked version.
    age_items = [item for item in items if item["kind"] == "age"]
    wanted = sorted({(item["ecosystem"], item["name"]) for item in age_items})
    if wanted:
        # Best effort only: a package that cannot be read here is
        # reported, item by item, below. Fetching in parallel first
        # keeps the number of packages from costing a request-time
        # each in sequence.
        def fetch(pair):
            try:
                return registry.crate_versions(pair[1]) if pair[0] == "cargo" \
                    else registry.npm_times(pair[1])
            except PublishDateUnreadable:
                return None

        with ThreadPoolExecutor(max_workers=MAX_WORKERS) as pool:
            list(pool.map(fetch, wanted))
    for item in items:
        path, name, version = item["path"], item["name"], item["version"]
        if item["kind"] == "fail":
            problems.append(f"FAIL: {path}: {item['reason']}")
            continue
        try:
            if item["ecosystem"] == "cargo":
                published, yanked = registry.crate(name, version)
            else:
                published = registry.npm_version(name, version)
                yanked = False
        except PublishDateUnreadable as exc:
            problems.append(f"FAIL: {path}: {name} {version}: {exc}")
            continue
        age = (now - published).total_seconds()
        if yanked:
            problems.append(
                f"FAIL: {path}: {name} {version}: yanked (published {published.isoformat()}, "
                f"age {format_age(age)}); yanked versions are never accepted, "
                f"exception or not")
            continue
        reason = exceptions.get((item["ecosystem"], name, version))
        if reason is not None and age < MIN_AGE_SECONDS:
            lines.append(f"ok: {path}: {name} {version} excepted as a security "
                         f"update: {reason} (see {EXCEPTIONS_FILE})")
            continue
        if age < MIN_AGE_SECONDS:
            old_enough_at = datetime.fromtimestamp(
                published.timestamp() + MIN_AGE_SECONDS, tz=timezone.utc)
            problems.append(
                f"FAIL: {path}: {name} {version}: published {published.isoformat()}, "
                f"age {format_age(age)} (< 7 days); old enough from "
                f"{old_enough_at.isoformat()}, or add an exception to {EXCEPTIONS_FILE} "
                f"(security updates are proposed at once, but still fail this check "
                f"until excepted)")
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
    items = []
    if args.base_dir or args.head_dir:
        for path in LOCKFILES:
            head_file = Path(args.head_dir or ".") / path
            if not head_file.exists():
                continue
            base_file = Path(args.base_dir or ".") / path
            base_text = base_file.read_text() if base_file.exists() else ""
            items.extend(changed_items(base_text, head_file.read_text(), path))
        return items
    base = subprocess.run(
        ["git", "merge-base", args.base_ref, args.head_ref],
        capture_output=True, text=True, check=True).stdout.strip()
    for path in LOCKFILES:
        items.extend(changed_items(git_show(base, path), git_show(args.head_ref, path), path))
    return items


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

    items = collect_changes(args)
    if not items:
        print("ok: no lockfile entry was added or changed")
        return 0
    problems, lines = check(items, Registry(fixtures), parse_exceptions(exceptions_text), now)
    for line in lines:
        print(line)
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        print(f"FAIL: {len(problems)} lockfile entry(ies) are too young, yanked, "
              f"from the wrong registry, or unreadable", file=sys.stderr)
        return 1
    print("ok: every added or changed lockfile entry is at least 7 days old, "
          "not yanked, and from its registry")
    return 0


if __name__ == "__main__":
    sys.exit(main())
