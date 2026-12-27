#!/usr/bin/env python3
"""Tests for check-lockfile-age.py, with made-up lockfiles and recorded
registry answers. No network: --fixtures replaces every lookup.

Run with: python3 .github/scripts/check-lockfile-age.test.py
"""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "check-lockfile-age.py"
NOW = "2026-12-27T12:00:00Z"  # a Sunday; ages below are relative to it


def cargo_lock(*packages):
    blocks = ['version = 4\n']
    for name, version in packages:
        blocks.append(
            f'[[package]]\nname = "{name}"\nversion = "{version}"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n')
    return "\n".join(blocks)


def npm_lock(*packages):
    entries = {}
    for name, version in packages:
        entries[f"node_modules/{name}"] = {"version": version}
    return json.dumps({"lockfileVersion": 3, "packages": entries})


class LockfileAgeTest(unittest.TestCase):
    def run_check(self, base, head, fixtures, exceptions=""):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        for directory, files in (("base", base), ("head", head)):
            for name, content in files.items():
                target = root / directory / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(content)
        fixture_file = root / "fixtures.json"
        fixture_file.write_text(json.dumps(fixtures))
        exceptions_file = root / "exceptions.txt"
        exceptions_file.write_text(exceptions)
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--base-dir", str(root / "base"),
             "--head-dir", str(root / "head"), "--fixtures", str(fixture_file),
             "--exceptions", str(exceptions_file), "--now", NOW],
            capture_output=True, text=True)
        return result

    def test_young_direct_package_fails(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.29.3"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"cargo:uuid": {"1.30.0": {"pubtime": "2026-12-22T23:56:27Z", "yanked": False}}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("uuid 1.30.0", result.stderr)
        self.assertIn("4.5 days", result.stderr)

    def test_young_indirect_package_fails(self):
        # syn is not in any manifest; it only moves because another
        # package's update re-resolves the tree.
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("syn", "3.0.10"))},
            {"Cargo.lock": cargo_lock(("syn", "3.0.11"))},
            {"cargo:syn": {"3.0.11": {"pubtime": "2026-12-27T10:00:00Z", "yanked": False}}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("syn 3.0.11", result.stderr)

    def test_old_package_passes(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("serde", "1.0.0"))},
            {"Cargo.lock": cargo_lock(("serde", "1.0.228"))},
            {"cargo:serde": {"1.0.228": {"pubtime": "2026-12-10T00:00:00Z", "yanked": False}}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("serde 1.0.228", result.stdout)
        self.assertIn("old enough", result.stdout)

    def test_yanked_package_fails_even_when_old(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.29.3"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"cargo:uuid": {"1.30.0": {"pubtime": "2026-12-10T00:00:00Z", "yanked": True}}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("yanked", result.stderr)

    def test_unreadable_date_fails(self):
        # No recorded answer for this crate: the lookup cannot be read.
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.29.3"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("uuid 1.30.0", result.stderr)
        self.assertIn("no recorded answer", result.stderr)

    def test_exception_for_exact_version_passes(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.29.3"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"cargo:uuid": {"1.30.0": {"pubtime": "2026-12-26T00:00:00Z", "yanked": False}}},
            exceptions="cargo uuid 1.30.0 CVE-2026-0001 security fix, must ship now\n")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("excepted", result.stdout)

    def test_exception_for_other_version_does_not_pass(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.29.3"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"cargo:uuid": {"1.30.0": {"pubtime": "2026-12-26T00:00:00Z", "yanked": False}}},
            exceptions="cargo uuid 1.29.4 some other fix\n")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)

    def test_young_npm_package_fails(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(("react", "19.2.0"))},
            {"npm:react": {"19.2.0": "2026-12-25T00:00:00.000Z"}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("react 19.2.0", result.stderr)

    def test_same_name_in_both_ecosystems_uses_each_registry(self):
        # `uuid` exists in both registries with different versions; the
        # Cargo lookup must not answer the npm lookup.
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.29.3")),
             "app/package-lock.json": npm_lock(("uuid", "10.0.0"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0")),
             "app/package-lock.json": npm_lock(("uuid", "11.0.0"))},
            {"cargo:uuid": {"1.30.0": {"pubtime": "2026-12-10T00:00:00Z", "yanked": False}},
             "npm:uuid": {"11.0.0": "2026-12-10T00:00:00.000Z"}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("uuid 11.0.0", result.stdout)

    def test_no_lockfile_change_passes_without_lookups(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("no lockfile version was added or changed", result.stdout)

    def test_unchanged_young_version_is_not_rechecked(self):
        # The base already had the young version; this pull request did
        # not add or change it, so no lookup is made.
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"), ("syn", "3.0.10"))},
            {"cargo:syn": {"3.0.10": {"pubtime": "2026-01-01T00:00:00Z", "yanked": False}}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
