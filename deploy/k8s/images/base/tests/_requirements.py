"""Fail loudly, in one line, when the runner lacks something these tests need.

The image under test is Ubuntu 24.04 (Python 3.12, with jq), so a missing
requirement is a wrong runner, not a product bug. Raising (not skipping)
keeps the run red instead of letting a gap hide.
"""

import shutil
import sys


def _fail(message: str):
    print(f"workspace tests: {message}", file=sys.stderr)
    raise RuntimeError(message)


def require_python_311() -> None:
    if sys.version_info < (3, 11):
        _fail(
            f"need Python 3.11+ (datetime.fromisoformat reads a trailing 'Z' only "
            f"from 3.11); this is Python {sys.version.split()[0]}"
        )


def require_jq() -> None:
    if shutil.which("jq") is None:
        _fail("need jq on PATH (the setup-command test runs it); jq not found")
