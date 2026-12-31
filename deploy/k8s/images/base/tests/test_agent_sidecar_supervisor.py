"""Tests for the agent sidecar supervisor (rootfs/usr/local/bin/agent-sidecar-supervisor), with a stub sidecar.

The supervisor runs the optional sidecar beside the agents in core and worker-host actors: it waits for quarkd's
config file, restarts the sidecar with backoff and when the config changes, and runs the setup command once per HOME.
"""

import json
import os
import re
import signal
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

from _requirements import require_jq

SUPERVISOR = Path(__file__).resolve().parents[1] / "rootfs/usr/local/bin/agent-sidecar-supervisor"
ENTRYPOINT = Path(__file__).resolve().parents[1] / "rootfs/usr/local/bin/workspace-entrypoint"

# Stub sidecar: logs one line per start (HOME and the keys the tests set), then lives until killed. With
# STUB_EXIT_AFTER set (in the config) it exits with status 3 after that many seconds instead.
STUB = """#!/bin/bash
echo "start home=$HOME color=${COLOR-<unset>} name=${NAME-<unset>} setup=${AGENT_SIDECAR_SETUP_COMMAND+set}" >>"$STUB_LOG"
echo $$ >"$STUB_LOG.pid"
if [ -n "${EXIT_AFTER-}" ]; then sleep "$EXIT_AFTER"; exit 3; fi
exec sleep 600
"""


class Supervisor(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.home = self.dir / "home"
        self.home.mkdir()
        self.cfg = self.dir / "tmp/config.env"
        self.log = self.dir / "stub.log"
        self.log.touch()
        self.bin = self.dir / "agent-sidecar"
        self.bin.write_text(STUB)
        self.bin.chmod(0o755)
        self.procs = []
        self.addCleanup(self.cleanup)

    def cleanup(self):
        for p in self.procs:
            if p.poll() is None:
                p.send_signal(signal.SIGTERM)
                try:
                    p.wait(5)
                except subprocess.TimeoutExpired:
                    p.kill()
            p.stderr.close()

    def env(self, **extra):
        return {
            "PATH": os.environ["PATH"],
            "HOME": str(self.home),
            "AGENT_SIDECAR_BIN": str(self.bin),
            "AGENT_SIDECAR_CONFIG": str(self.cfg),
            "AGENT_SIDECAR_POLL": "0.1",
            "AGENT_SIDECAR_STOP_GRACE": "2",
            "STUB_LOG": str(self.log),
            **extra,
        }

    def start(self, **extra):
        p = subprocess.Popen(
            ["bash", str(SUPERVISOR)], env=self.env(**extra), stderr=subprocess.PIPE, text=True
        )
        self.procs.append(p)
        return p

    def write_config(self, text):
        """The way quarkd does: a temp file in the same directory, then a rename."""
        self.cfg.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.cfg.with_name("config.env.tmp")
        tmp.write_text(text)
        tmp.rename(self.cfg)

    def starts(self):
        return self.log.read_text().splitlines()

    def wait_for(self, what, cond, timeout=10):
        end = time.time() + timeout
        while time.time() < end:
            if cond():
                return
            time.sleep(0.05)
        self.fail(f"timed out waiting for {what}; stub log: {self.starts()}")

    def test_nothing_installed_exits_at_once(self):
        self.bin.unlink()
        self.write_config("COLOR=red\n")
        p = self.start()
        self.assertEqual(p.wait(5), 0)
        self.assertEqual(self.starts(), [])

    def test_waits_for_config_then_starts_with_home_and_keys(self):
        p = self.start()
        time.sleep(0.5)
        self.assertEqual(self.starts(), [])
        self.assertIsNone(p.poll())
        self.write_config('# a comment\n\nCOLOR=red\nexport NAME="two words"\nnot a pair\r\n1BAD=x\n')
        self.wait_for("the start", lambda: len(self.starts()) == 1)
        self.assertEqual(self.starts(), [f"start home={self.home} color=red name=two words setup="])

    def test_config_values_are_not_expanded_or_executed(self):
        marker = self.dir / "executed"
        self.write_config(f"COLOR=$(touch {marker})\nNAME='a b'\n")
        self.start()
        self.wait_for("the start", lambda: len(self.starts()) == 1)
        self.assertEqual(self.starts(), [f"start home={self.home} color=$(touch {marker}) name=a b setup="])
        self.assertFalse(marker.exists())

    def test_reads_quarkd_s_file_as_a_shell_would(self):
        """quarkd writes a comment, then KEY='value' lines whose values hold no ' (crates/quarkd/src/agent_sidecar.rs):
        the supervisor gets each value exactly, $ and double quotes included."""
        self.write_config(
            "# The agent sidecar's settings, from Quark Cloud. quarkd replaces this file when they change.\n"
            "COLOR='a \"b\" $HOME=c'\n"
            "NAME='dp_1-worker-host-1'\n"
        )
        self.start()
        self.wait_for("the start", lambda: len(self.starts()) == 1)
        self.assertEqual(
            self.starts(), [f'start home={self.home} color=a "b" $HOME=c name=dp_1-worker-host-1 setup=']
        )
        out = subprocess.run(
            ["sh", "-c", 'set -a; . "$1"; printf %s "$COLOR"', "sh", str(self.cfg)],
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertEqual(out.stdout, 'a "b" $HOME=c')

    def test_restarts_when_it_exits_with_backoff(self):
        self.write_config("EXIT_AFTER=0\n")
        self.start(AGENT_SIDECAR_BACKOFF_MAX="2")
        # Delays 1 s, then 2 s: three starts take about 3 s, and the fourth about 5 s.
        self.wait_for("three starts", lambda: len(self.starts()) >= 3, timeout=10)
        self.assertLess(len(self.starts()), 5)

    def test_restarts_when_the_config_changes(self):
        self.write_config("COLOR=red\n")
        self.start()
        self.wait_for("the first start", lambda: len(self.starts()) == 1)
        self.write_config("COLOR=blue\n")
        self.wait_for("the restart", lambda: len(self.starts()) == 2)
        self.assertIn("color=blue", self.starts()[1])
        # The same content again (a rewrite with no change) is not a restart; a removed file leaves it running.
        self.write_config("COLOR=blue\n")
        self.cfg.unlink()
        time.sleep(0.6)
        self.assertEqual(len(self.starts()), 2)
        self.write_config("COLOR=green\n")
        self.wait_for("the third start", lambda: len(self.starts()) == 3)
        self.assertIn("color=green", self.starts()[2])

    def test_term_stops_the_sidecar(self):
        self.write_config("COLOR=red\n")
        p = self.start()
        self.wait_for("the start", lambda: len(self.starts()) == 1)
        pid = int(Path(f"{self.log}.pid").read_text())
        p.send_signal(signal.SIGTERM)
        self.assertEqual(p.wait(10), 0)
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)

    def test_setup_runs_once_per_home_and_sees_the_config(self):
        out = self.dir / "setup.out"
        self.write_config(f'COLOR=red\nAGENT_SIDECAR_SETUP_COMMAND=echo "$COLOR $HOME" >>{out}\n')
        p = self.start()
        self.wait_for("the start", lambda: len(self.starts()) == 1)
        self.assertEqual(out.read_text(), f"red {self.home}\n")
        self.assertTrue((self.home / ".local/state/workspace/agent-sidecar-setup").exists())
        # A restart (config change), and a new supervisor (boot) on the same HOME: no second setup.
        self.write_config(f'COLOR=blue\nAGENT_SIDECAR_SETUP_COMMAND=echo "$COLOR $HOME" >>{out}\n')
        self.wait_for("the restart", lambda: len(self.starts()) == 2)
        p.send_signal(signal.SIGTERM)
        p.wait(10)
        self.start()
        self.wait_for("the start after a boot", lambda: len(self.starts()) == 3)
        self.assertEqual(out.read_text(), f"red {self.home}\n")

    def test_failed_setup_is_retried_and_does_not_stop_the_sidecar(self):
        out = self.dir / "setup.out"
        self.write_config(f"AGENT_SIDECAR_SETUP_COMMAND=echo try >>{out}; exit 1\n")
        self.start()
        self.wait_for("the start", lambda: len(self.starts()) == 1)
        self.assertFalse((self.home / ".local/state/workspace/agent-sidecar-setup").exists())
        self.write_config(f"AGENT_SIDECAR_SETUP_COMMAND=echo try >>{out}\n")
        self.wait_for("the restart", lambda: len(self.starts()) == 2)
        self.assertEqual(out.read_text(), "try\ntry\n")
        self.assertTrue((self.home / ".local/state/workspace/agent-sidecar-setup").exists())

    def test_setup_leaves_seeded_agent_config_to_its_own_command(self):
        """The supervisor adds no file of its own to the agents' config: only the setup command's own writes."""
        require_jq()
        claude = self.home / ".claude.json"
        claude.write_text('{"mcpServers": {"chrome-devtools": {"command": "x"}}}')
        self.write_config(
            "AGENT_SIDECAR_SETUP_COMMAND=jq '.mcpServers.extra = {command: \"y\"}' ~/.claude.json "
            "> ~/.claude.json.new && mv ~/.claude.json.new ~/.claude.json\n"
        )
        self.start()
        self.wait_for("the start", lambda: len(self.starts()) == 1)
        self.assertEqual(sorted(json.loads(claude.read_text())["mcpServers"]), ["chrome-devtools", "extra"])


class Entrypoint(unittest.TestCase):
    """The entrypoint starts the supervisor in core and worker-host actors only, and never waits for it."""

    def test_started_in_core_and_worker_roles_before_anything_blocks(self):
        text = ENTRYPOINT.read_text()
        # Exactly one start, inside a `case` on the role: the pattern list is
        # the set of roles, and the body is checked line by line below, so a
        # reformatted case still passes and a start in any other role fails.
        self.assertEqual(text.count("/usr/local/bin/agent-sidecar-supervisor"), 1)
        match = re.search(
            r'case\s+"\$\{QUARK_ROLE:-\}"\s+in\s+([^)]+)\)(.*?)\s*;;', text, re.S
        )
        self.assertIsNotNone(match, "no case on QUARK_ROLE starts the supervisor")
        self.assertEqual({p.strip() for p in match.group(1).split("|")}, {"core", "worker"})
        lines = [line.strip() for line in match.group(2).splitlines() if line.strip()]
        # In the background, and its pid kept for the restore's keep file:
        # the `keep+=("$!")` must be the line right after the start.
        self.assertEqual(len(lines), 2, lines)
        self.assertEqual(lines[0], "/usr/local/bin/agent-sidecar-supervisor &")
        self.assertEqual(lines[1], 'keep+=("$!")')
        start = text.index("/usr/local/bin/agent-sidecar-supervisor")
        # Before the core waits for core.env, so a missing settings file never delays it (or leaks into its env).
        self.assertLess(start, text.index('until [ -s "$core_dir/core.env" ]'))
        # The case runs in the main shell: a quarkd or relay failure to start can't be hidden by it, and `$!` below
        # still names quarkd or the relay (the last background job in each branch).
        self.assertLess(start, text.index("quark=$!"))

    def test_syntax(self):
        for f in (ENTRYPOINT, SUPERVISOR):
            subprocess.run(["bash", "-n", str(f)], check=True)


if __name__ == "__main__":
    unittest.main()
