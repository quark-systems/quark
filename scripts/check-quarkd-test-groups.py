#!/usr/bin/env python3
"""Fail when a file in crates/quarkd/tests/ is in no test binary.

crates/quarkd sets `autotests = false`, so Cargo will not discover a
new tests/*.rs file on its own. Every such file must be either a
`[[test]]` entry in crates/quarkd/Cargo.toml (a solo binary) or
included by exactly one tests/group_*.rs wrapper via `#[path = "..."]`.
Group wrappers and the shared tests/common/ directory are not test
files themselves.

Usage: scripts/check-quarkd-test-groups.py [repo-root]
"""

import re
import sys
from collections import Counter
from pathlib import Path

TEST_PATH = re.compile(r'^\s*path\s*=\s*"tests/([^"]+\.rs)"', re.M)
GROUP_INCLUDE = re.compile(r'#\[path\s*=\s*"([^"]+\.rs)"\]')


def main() -> int:
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
    crate = root / "crates" / "quarkd"
    tests_dir = crate / "tests"

    declared: list[str] = []
    for name in TEST_PATH.findall((crate / "Cargo.toml").read_text()):
        declared.append(name)
    wrappers = [p.name for p in sorted(tests_dir.glob("group_*.rs"))]

    included: list[str] = []
    for wrapper in wrappers:
        for name in GROUP_INCLUDE.findall((tests_dir / wrapper).read_text()):
            included.append(name)

    covered = Counter(declared + included)
    # on_disk: every top-level tests/*.rs except group wrappers.
    on_disk = {p.name for p in tests_dir.glob("*.rs") if p.name not in wrappers}

    problems: list[str] = []
    for name in sorted(covered):
        if covered[name] > 1:
            problems.append(f"{name}: in {covered[name]} test binaries")
        if name not in wrappers and name not in on_disk:
            problems.append(f"{name}: declared/included but missing on disk")
    for name in sorted(on_disk - set(covered)):
        problems.append(
            f"{name}: in no [[test]] and in no group_*.rs "
            "(add it to one, or give it a solo [[test]])"
        )
    if wrappers and not any(w in declared for w in wrappers):
        problems.append("a group_*.rs wrapper is not declared as a [[test]]")

    if problems:
        print("quarkd test groups:", file=sys.stderr)
        for problem in problems:
            print(f"  - {problem}", file=sys.stderr)
        return 1
    print(
        f"quarkd tests: {len(on_disk)} files covered exactly once "
        f"({len(wrappers)} groups, {len(declared) - len(wrappers)} solo binaries)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
