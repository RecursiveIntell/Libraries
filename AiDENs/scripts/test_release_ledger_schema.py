#!/usr/bin/env python3
"""Regression checks for the current release ledger's promotion hold."""
import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "assert_release_ledger_schema.py"
LEDGER = Path("docs/codex-runs/CURRENT_RUN.json")


class ReleaseLedgerTest(unittest.TestCase):
    def setUp(self):
        self.current = json.loads((ROOT / LEDGER).read_text(encoding="utf-8"))

    def run_gate(self, doc):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / LEDGER).parent.mkdir(parents=True)
            (root / LEDGER).write_text(json.dumps(doc), encoding="utf-8")
            for name in ("SOURCE_BASIS.md", "SUPPORT_PROFILE.md"):
                (root / name).touch()
            return subprocess.run(
                [sys.executable, "-I", "-B", str(SCRIPT), str(root)],
                check=False, capture_output=True, text=True,
            )

    def test_current_candidate(self):
        result = self.run_gate(self.current)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_historical_text_does_not_attest(self):
        for key in ("build_certified", "package_certified", "extracted_replay_certified"):
            with self.subTest(key=key):
                doc = copy.deepcopy(self.current)
                doc[key] = True
                doc["evidence"] = doc["historical_evidence"]
                result = self.run_gate(doc)
                self.assertEqual(result.returncode, 2)
                self.assertIn(f"{key}=true requires independent release attestation", result.stderr)

    def test_candidate_cannot_claim_promotion(self):
        doc = copy.deepcopy(self.current)
        doc["certification_status"] = "certified"
        result = self.run_gate(doc)
        self.assertEqual(result.returncode, 2)
        self.assertIn("certified status requires independent release attestation", result.stderr)

    def test_nested_status_cannot_overstate_certification(self):
        doc = copy.deepcopy(self.current)
        doc["status"]["certification"] = "certified"
        result = self.run_gate(doc)
        self.assertEqual(result.returncode, 2)
        self.assertIn("status.certification must mirror certification_status", result.stderr)

    def test_missing_scope_document_fails(self):
        doc = copy.deepcopy(self.current)
        doc["build_scope_file"] = "unavailable.md"
        result = self.run_gate(doc)
        self.assertEqual(result.returncode, 2)
        self.assertIn("build_scope_file must name an existing file", result.stderr)


if __name__ == "__main__":
    unittest.main()
