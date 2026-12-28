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
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def cargo_lock(*packages):
    """Each package: (name, version) or (name, version, source, checksum)."""
    blocks = ['version = 4\n']
    for package in packages:
        name, version = package[0], package[1]
        source = package[2] if len(package) > 2 else REGISTRY
        checksum = package[3] if len(package) > 3 else f"cksum-{name}-{version}"
        block = f'[[package]]\nname = "{name}"\nversion = "{version}"\n'
        if source:
            block += f'source = "{source}"\n'
        if checksum:
            block += f'checksum = "{checksum}"\n'
        blocks.append(block)
    return "\n".join(blocks)


def npm_lock(*packages):
    """Each package: (name, version) with registry defaults, or a dict
    with name, version, key (the node_modules path), resolved,
    integrity, link, inBundle or name_field (the entry's `name`)."""
    entries = {}
    for package in packages:
        if isinstance(package, dict):
            entry = {
                "version": package["version"],
                "resolved": package.get("resolved", f"https://registry.npmjs.org/{package['name']}/-/{package['name']}.tgz"),
            }
            if "integrity" in package:
                entry["integrity"] = package["integrity"]
            elif not package.get("no_integrity"):
                entry["integrity"] = "sha512-test"
            if package.get("link"):
                entry["link"] = True
            if package.get("inBundle"):
                entry["inBundle"] = True
            if "name_field" in package:
                entry["name"] = package["name_field"]
            key = package.get('key', package['name'])
            if "node_modules/" not in key:
                key = f"node_modules/{key}"
        else:
            name, version = package[0], package[1]
            entry = {"version": version,
                     "resolved": f"https://registry.npmjs.org/{name}/-/{name}.tgz"}
            if len(package) > 2:
                entry["integrity"] = package[2]
            key = f"node_modules/{name}"
        entries[key] = entry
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
        self.assertIn("CVE-2026-0001", result.stdout)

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
            {"app/package-lock.json": npm_lock(("react", "19.2.0", "sha512-test"))},
            {"npm:react": {"19.2.0": "2026-12-25T00:00:00.000Z"}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("react 19.2.0", result.stderr)

    def test_no_lockfile_change_passes_without_lookups(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("no lockfile entry was added or changed", result.stdout)

    def test_unchanged_young_version_is_not_rechecked(self):
        # The base already had the young version; this pull request did
        # not add or change it, so no lookup is made.
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"), ("syn", "3.0.10"))},
            {"cargo:syn": {"3.0.10": {"pubtime": "2026-01-01T00:00:00Z", "yanked": False}}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_new_git_source_package_fails(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("serde", "1.0.228"))},
            {"Cargo.lock": cargo_lock(("serde", "1.0.228"),
                                      ("evil", "0.1.0",
                                       "git+https://github.com/example/evil?rev=abc123"))},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("evil 0.1.0", result.stderr)
        self.assertIn("not crates.io", result.stderr)

    def test_source_moving_from_crates_io_to_git_fails(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0",
                                       "git+https://github.com/example/uuid?rev=abc123"))},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("uuid 1.30.0", result.stderr)
        self.assertIn("not crates.io", result.stderr)

    def test_checksum_change_at_same_version_fails(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0", REGISTRY, "aaa"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0", REGISTRY, "bbb"))},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("checksum changed", result.stderr)

    def test_other_cargo_registry_fails(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("serde", "1.0.228"))},
            {"Cargo.lock": cargo_lock(("serde", "1.0.228"),
                                      ("uuid", "1.30.0",
                                       "registry+https://example.invalid/index"))},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("uuid 1.30.0", result.stderr)
        self.assertIn("not crates.io", result.stderr)

    def test_workspace_and_path_packages_are_allowed(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("serde", "1.0.228"))},
            {"Cargo.lock": cargo_lock(("serde", "1.0.228"),
                                      ("quarkd", "0.1.0", "", ""))},
            {})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_npm_resolved_moving_to_another_host_fails(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                {"name": "react", "version": "19.0.0",
                 "resolved": "https://mirror.example.invalid/react-19.0.0.tgz"})},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("react 19.0.0", result.stderr)
        self.assertIn("not https://registry.npmjs.org", result.stderr)

    def test_npm_integrity_change_at_same_version_fails(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(
                {"name": "react", "version": "19.0.0", "integrity": "sha512-aaa"})},
            {"app/package-lock.json": npm_lock(
                {"name": "react", "version": "19.0.0", "integrity": "sha512-bbb"})},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("integrity changed", result.stderr)

    def test_npm_integrity_change_on_one_of_two_installations_fails(self):
        # Same identity at two installation paths; only the root entry's
        # integrity changes, the nested one is left alone.
        base = npm_lock(
            {"name": "react", "version": "19.0.0", "integrity": "sha512-aaa"},
            {"name": "react", "key": "other/node_modules/react",
             "version": "19.0.0", "integrity": "sha512-aaa"})
        head = npm_lock(
            {"name": "react", "version": "19.0.0", "integrity": "sha512-bbb"},
            {"name": "react", "key": "other/node_modules/react",
             "version": "19.0.0", "integrity": "sha512-aaa"})
        result = self.run_check(
            {"app/package-lock.json": base}, {"app/package-lock.json": head}, {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("integrity changed", result.stderr)

    def test_checksum_removed_at_same_version_fails(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0", REGISTRY, "aaa"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0", REGISTRY, ""))},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("checksum removed", result.stderr)

    def test_new_crates_io_package_without_checksum_fails(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("serde", "1.0.228"))},
            {"Cargo.lock": cargo_lock(("serde", "1.0.228"),
                                      ("uuid", "1.30.0", REGISTRY, ""))},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("uuid 1.30.0", result.stderr)
        self.assertIn("no checksum", result.stderr)

    def test_integrity_removed_at_same_version_fails(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(
                {"name": "react", "version": "19.0.0", "integrity": "sha512-aaa"})},
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("integrity removed", result.stderr)

    def test_new_npm_package_without_integrity_fails(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                ("react", "19.0.0"),
                {"name": "vue", "version": "3.5.0", "no_integrity": True})},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("vue 3.5.0", result.stderr)
        self.assertIn("no integrity", result.stderr)

    def test_in_bundle_with_resolved_on_another_host_fails(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                ("react", "19.0.0"),
                {"name": "sneaky", "version": "1.0.0", "inBundle": True,
                 "resolved": "https://mirror.example.invalid/sneaky-1.0.0.tgz"})},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("sneaky 1.0.0", result.stderr)
        self.assertIn("not https://registry.npmjs.org", result.stderr)

    def test_one_bundled_occurrence_does_not_excuse_another(self):
        # The same identity at two paths: one bundled with no resolved,
        # one a real registry package whose integrity changed. Judging
        # each occurrence by itself must still fail.
        base = npm_lock(
            {"name": "react", "version": "19.0.0", "integrity": "sha512-aaa"},
            {"name": "react", "key": "other/node_modules/react",
             "version": "19.0.0", "inBundle": True})
        head = npm_lock(
            {"name": "react", "version": "19.0.0", "integrity": "sha512-bbb"},
            {"name": "react", "key": "other/node_modules/react",
             "version": "19.0.0", "inBundle": True})
        result = self.run_check(
            {"app/package-lock.json": base}, {"app/package-lock.json": head}, {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("integrity changed", result.stderr)

    def test_npm_key_nested_under_another_directory_is_checked(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                ("react", "19.0.0"),
                {"name": "g", "key": "web/node_modules/g", "version": "1.0.0"})},
            {"npm:g": {"1.0.0": "2026-12-10T00:00:00.000Z"}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("g 1.0.0", result.stdout)

    def test_npm_http_resolved_fails(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                {"name": "vue", "version": "3.5.0",
                 "resolved": "http://registry.npmjs.org/vue/-/vue-3.5.0.tgz",
                 "integrity": "sha512-aaa"})},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("vue 3.5.0", result.stderr)
        self.assertIn("not https://registry.npmjs.org", result.stderr)

    def test_npm_hoisted_path_with_changed_integrity_fails(self):
        # The package moves from a nested path to the root path, and
        # its integrity changes at the same version and resolved URL.
        base = npm_lock(
            {"name": "react", "key": "parent/node_modules/react",
             "version": "19.0.0", "integrity": "sha512-aaa"})
        head = npm_lock(
            {"name": "react", "version": "19.0.0", "integrity": "sha512-bbb"})
        result = self.run_check(
            {"app/package-lock.json": base}, {"app/package-lock.json": head}, {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("integrity changed", result.stderr)

    def test_exception_does_not_excuse_a_yanked_crate(self):
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.29.3"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0"))},
            {"cargo:uuid": {"1.30.0": {"pubtime": "2026-12-26T00:00:00Z", "yanked": True}}},
            exceptions="cargo uuid 1.30.0 CVE-2026-0001 security fix, must ship now\n")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("yanked", result.stderr)

    def test_new_identity_with_one_bare_installation_fails(self):
        # The same new identity at two paths: one with integrity, one
        # without. Accepting the first must not excuse the second.
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                ("react", "19.0.0"),
                {"name": "vue", "version": "3.5.0", "integrity": "sha512-aaa"},
                {"name": "vue", "key": "parent/node_modules/vue",
                 "version": "3.5.0", "no_integrity": True})},
            {"npm:vue": {"3.5.0": "2026-12-10T00:00:00.000Z"}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("vue 3.5.0", result.stderr)
        self.assertIn("no integrity", result.stderr)

    def test_new_identity_with_conflicting_integrity_fails(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                ("react", "19.0.0"),
                {"name": "vue", "version": "3.5.0", "integrity": "sha512-aaa"},
                {"name": "vue", "key": "parent/node_modules/vue",
                 "version": "3.5.0", "integrity": "sha512-bbb"})},
            {"npm:vue": {"3.5.0": "2026-12-10T00:00:00.000Z"}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("different integrity", result.stderr)

    def test_resolved_change_with_integrity_change_fails(self):
        # Same key, same name and version, but the resolved URL and
        # the integrity both change: the integrity comparison must
        # not be bypassed by the new URL.
        result = self.run_check(
            {"app/package-lock.json": npm_lock(
                {"name": "react", "version": "19.0.0",
                 "resolved": "https://registry.npmjs.org/react/-/react-19.0.0.tgz",
                 "integrity": "sha512-aaa"})},
            {"app/package-lock.json": npm_lock(
                {"name": "react", "version": "19.0.0",
                 "resolved": "https://registry.npmjs.org/react/-/react-19.0.0.tgz?download=1",
                 "integrity": "sha512-bbb"})},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("integrity changed", result.stderr)

    def test_lockfile_version_1_without_packages_map_fails(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": json.dumps(
                {"lockfileVersion": 1,
                 "dependencies": {"react": {"version": "19.2.0"}}})},
            {})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("no packages map", result.stderr)
        self.assertIn("lockfileVersion 1", result.stderr)

    def test_npm_deleting_one_installation_passes(self):
        # Removing a duplicate installation path is not stripping an
        # integrity field from the one that remains.
        base = npm_lock(
            {"name": "react", "version": "19.0.0", "integrity": "sha512-aaa"},
            {"name": "react", "key": "other/node_modules/react",
             "version": "19.0.0", "integrity": "sha512-aaa"})
        head = npm_lock(
            {"name": "react", "version": "19.0.0", "integrity": "sha512-aaa"})
        result = self.run_check(
            {"app/package-lock.json": base}, {"app/package-lock.json": head}, {})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_npm_integrity_added_where_there_was_none_passes(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                {"name": "react", "version": "19.0.0", "integrity": "sha512-aaa"})},
            {})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_npm_links_and_bundled_packages_are_allowed(self):
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                ("react", "19.0.0"),
                {"name": "local-pkg", "version": "1.0.0", "link": True,
                 "resolved": "file:../local-pkg"},
                {"name": "bundled", "version": "1.0.0", "inBundle": True,
                 "resolved": ""})},
            {})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_npm_alias_is_looked_up_under_its_name_field(self):
        # The lockfile key is the alias; the entry's `name` is the real
        # package, and only the real name has a recorded answer.
        result = self.run_check(
            {"app/package-lock.json": npm_lock(("react", "19.0.0"))},
            {"app/package-lock.json": npm_lock(
                {"name": "my-react", "key": "my-react", "version": "19.2.0",
                 "name_field": "react"})},
            {"npm:react": {"19.2.0": "2026-12-10T00:00:00.000Z"}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("react 19.2.0", result.stdout)

    def test_same_name_in_both_ecosystems_uses_each_registry(self):
        # `uuid` exists in both registries with different versions; the
        # Cargo lookup must not answer the npm lookup.
        result = self.run_check(
            {"Cargo.lock": cargo_lock(("uuid", "1.29.3")),
             "app/package-lock.json": npm_lock(("uuid", "10.0.0"))},
            {"Cargo.lock": cargo_lock(("uuid", "1.30.0")),
             "app/package-lock.json": npm_lock(("uuid", "11.0.0", "sha512-test"))},
            {"cargo:uuid": {"1.30.0": {"pubtime": "2026-12-10T00:00:00Z", "yanked": False}},
             "npm:uuid": {"11.0.0": "2026-12-10T00:00:00.000Z"}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("uuid 11.0.0", result.stdout)


if __name__ == "__main__":
    unittest.main()
