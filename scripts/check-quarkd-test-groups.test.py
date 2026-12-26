#!/usr/bin/env python3
"""Tests for check-quarkd-test-groups.py, on made-up crate folders.

Run: python3 scripts/check-quarkd-test-groups.test.py
"""

import importlib.util
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "check_quarkd_test_groups",
    Path(__file__).with_name("check-quarkd-test-groups.py"),
)
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


def make_root(files, cargo, groups=None):
    """files: names in tests/; cargo: [[test]] path entries; groups: name -> includes."""
    root = Path(tempfile.mkdtemp())
    tests = root / "crates" / "quarkd" / "tests"
    tests.mkdir(parents=True)
    for name in files:
        (tests / name).write_text("")
    for group, includes in (groups or {}).items():
        body = "".join(f'#[path = "{inc}"]\nmod {inc[:-3]};\n' for inc in includes)
        (tests / group).write_text(body)
    entries = "".join(f'[[test]]\nname = "{p[:-3]}"\npath = "tests/{p}"\n' for p in cargo)
    (root / "crates" / "quarkd" / "Cargo.toml").write_text(entries)
    return root


class CheckTestGroups(unittest.TestCase):
    def test_all_right(self):
        root = make_root(
            ["a.rs", "b.rs", "solo.rs"],
            ["group_g.rs", "solo.rs"],
            {"group_g.rs": ["a.rs", "b.rs"]},
        )
        self.assertEqual(check.problems(root), [])

    def test_file_in_nothing(self):
        root = make_root(["a.rs", "orphan.rs"], ["group_g.rs"], {"group_g.rs": ["a.rs"]})
        self.assertEqual(len(check.problems(root)), 1)
        self.assertIn("orphan.rs", check.problems(root)[0])

    def test_file_in_two_groups(self):
        root = make_root(
            ["a.rs", "b.rs"],
            ["group_g.rs", "group_h.rs"],
            {"group_g.rs": ["a.rs", "b.rs"], "group_h.rs": ["b.rs"]},
        )
        self.assertTrue(any("b.rs" in p and "2 test binaries" in p for p in check.problems(root)))

    def test_wrapper_not_declared(self):
        root = make_root(
            ["a.rs", "b.rs"],
            ["solo.rs"],
            {"group_g.rs": ["a.rs"], "group_h.rs": ["b.rs"]},
        )
        (root / "crates" / "quarkd" / "tests" / "solo.rs").write_text("")
        found = check.problems(root)
        self.assertTrue(any("group_g.rs" in p and "no [[test]]" in p for p in found))
        self.assertTrue(any("group_h.rs" in p and "no [[test]]" in p for p in found))

    def test_declared_file_missing(self):
        root = make_root(["a.rs"], ["group_g.rs", "ghost.rs"], {"group_g.rs": ["a.rs"]})
        self.assertTrue(any("ghost.rs" in p and "missing on disk" in p for p in check.problems(root)))

    def test_included_file_missing(self):
        root = make_root(["a.rs"], ["group_g.rs"], {"group_g.rs": ["a.rs", "ghost.rs"]})
        self.assertTrue(any("ghost.rs" in p and "missing on disk" in p for p in check.problems(root)))


if __name__ == "__main__":
    unittest.main()
