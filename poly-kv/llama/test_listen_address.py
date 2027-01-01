#!/usr/bin/env python3
"""The address the setup scripts give Ollama. Run: python3 llama/test_listen_address.py

The scripts run for real in an empty home, with stand-ins for every command that would change the
machine.
"""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
STAND_IN = """#!/bin/bash
[ "$1" = tee ] && cat > "$UNIT_FILE"
exit 0
"""


class ListenAddress(unittest.TestCase):
    def unit_written_by(self, script, **environment):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            commands = root / "bin"
            commands.mkdir()
            for name in ("sudo", "sleep", "ollama", "nvidia-smi"):
                (commands / name).write_text(STAND_IN)
                (commands / name).chmod(0o755)
            server = root / "Coding/llama.cpp/build/bin/llama-server"
            server.parent.mkdir(parents=True)
            server.touch()
            unit = root / "unit"
            result = subprocess.run(
                ["bash", str(HERE / script)],
                env={
                    "PATH": f"{commands}:{os.environ['PATH']}",
                    "HOME": folder,
                    "UNIT_FILE": str(unit),
                    **environment,
                },
                capture_output=True,
                text=True,
            )
            self.assertTrue(unit.exists(), result.stdout + result.stderr)
            return unit.read_text().splitlines()

    def test_only_this_machine_by_default(self):
        for script in ("install.sh", "final-config.sh"):
            lines = self.unit_written_by(script)
            self.assertEqual(lines[0], "[Service]")
            self.assertIn("Environment=OLLAMA_HOST=127.0.0.1:11434", lines)

    def test_another_address_on_request(self):
        for script in ("install.sh", "final-config.sh"):
            lines = self.unit_written_by(script, OLLAMA_LISTEN="192.0.2.7:11434")
            self.assertIn("Environment=OLLAMA_HOST=192.0.2.7:11434", lines)


if __name__ == "__main__":
    unittest.main()
