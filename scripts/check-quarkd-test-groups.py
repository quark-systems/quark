#!/usr/bin/env python3
"""Fail when a file in crates/quarkd/tests/ is in no test binary.

crates/quarkd sets `autotests = false`, so Cargo will not discover a
new tests/*.rs file on its own. Every such file must be either a
`[[test]]` entry in crates/quarkd/Cargo.toml (a solo binary) or
included by exactly one tests/group_*.rs wrapper via `#[path = "..."]`,
and every wrapper must itself be declared as a `[[test]]` (otherwise
its files are "covered" but never run). Group wrappers and the shared
tests/common/ directory are not test files themselves.

Usage: scripts/check-quarkd-test-groups.py [repo-root]
"""

import re
import sys
from collections import Counter
from pathlib import Path

TEST_PATH = re.compile(r'^\s*path\s*=\s*"tests/([^"]+\.rs)"', re.M)
GROUP_INCLUDE = re.compile(r'#\[path\s*=\s*"([^"]+\.rs)"\]')


def problems(root: Path) -> list[str]:
    crate = root / "crates" / "quarkd"
    tests_dir = crate / "tests"

    declared = TEST_PATH.findall((crate / "Cargo.toml").read_text())
    wrappers = sorted(p.name for p in tests_dir.glob("group_*.rs"))

    included: list[str] = []
    for wrapper in wrappers:
        included += GROUP_INCLUDE.findall((tests_dir / wrapper).read_text())

    on_disk = {p.name for p in tests_dir.glob("*.rs") if p.name not in wrappers}

    found: list[str] = []
    for name in sorted(set(declared)):
        if name not in wrappers and name not in on_disk:
            found.append(f"{name}: declared as a [[test]] but missing on disk")
    for wrapper in wrappers:
        if wrapper not in declared:
            found.append(
                f"{wrapper}: a group wrapper with no [[test]] entry, "
                "so its files never run"
            )
    for name, count in sorted(Counter(declared + included).items()):
        if count > 1:
            found.append(f"{name}: in {count} test binaries")
        if name not in wrappers and name not in on_disk:
            found.append(f"{name}: included by a group but missing on disk")
    for name in sorted(on_disk - set(declared) - set(included)):
        found.append(
            f"{name}: in no [[test]] and in no group_*.rs "
            "(add it to one, or give it a solo [[test]])"
        )
    return found


def main() -> int:
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
    found = problems(root)
    if found:
        print("quarkd test groups:", file=sys.stderr)
        for problem in found:
            print(f"  - {problem}", file=sys.stderr)
        return 1
    crate = root / "crates" / "quarkd"
    declared = TEST_PATH.findall((crate / "Cargo.toml").read_text())
    wrappers = [p.name for p in (crate / "tests").glob("group_*.rs")]
    on_disk = {
        p.name for p in (crate / "tests").glob("*.rs") if p.name not in wrappers
    }
    print(
        f"quarkd tests: {len(on_disk)} files covered exactly once "
        f"({len(wrappers)} groups, {len(declared) - len(wrappers)} solo binaries)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
