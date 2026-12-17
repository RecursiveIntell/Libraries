#!/usr/bin/env python3
from __future__ import annotations

import json
import re
import sys
from pathlib import Path

ROOT = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
LEDGER = ROOT / "docs" / "codex-runs" / "CURRENT_RUN.json"
RUN_RE = re.compile(r"^P\d+[A-Z]?$", re.I)
CERT_STATUSES = {"uncertified", "blocked", "failed", "certified", "candidate"}
REQUIRED_STR = [
    "schema_version", "project", "last_certified_run", "active_run", "target_run",
    "parent_run", "active_run_role", "certification_status", "support_label",
    "build_scope_file", "known_limitations_file",
]
REQUIRED_BOOL = [
    "feature_expansion_allowed", "boundary_compiler_deferred", "runtime_receipt_changes_deferred",
    "build_certified", "package_certified", "extracted_replay_certified",
]
REQUIRED_EVIDENCE_KEYS = [
    "build_receipt", "cargo_metadata_log", "fmt_log", "check_log", "test_log", "clippy_log",
    "package_manifest", "package_findings", "package_report", "package_replay_receipt", "final_verify_log",
]


def fail(msg: str) -> int:
    print(f"FAIL: {msg}", file=sys.stderr)
    return 2


def main() -> int:
    if not LEDGER.exists():
        return fail(f"missing {LEDGER.relative_to(ROOT)}")
    try:
        data = json.loads(LEDGER.read_text(encoding="utf-8"))
    except Exception as e:
        return fail(f"invalid JSON in {LEDGER.relative_to(ROOT)}: {e}")

    errors: list[str] = []
    for key in REQUIRED_STR:
        if not isinstance(data.get(key), str) or not data.get(key).strip():
            errors.append(f"{key} must be a non-empty string")
    for key in REQUIRED_BOOL:
        if not isinstance(data.get(key), bool):
            errors.append(f"{key} must be boolean")

    if data.get("schema_version") != "aidens.current-run.v1":
        errors.append("schema_version must be aidens.current-run.v1")
    if data.get("project") != "AiDENs":
        errors.append("project must be AiDENs")

    for key in ["last_certified_run", "active_run", "target_run", "parent_run"]:
        value = str(data.get(key, ""))
        if not RUN_RE.match(value):
            errors.append(f"{key} has invalid run id: {value!r}")

    if str(data.get("target_run", "")).upper() != str(data.get("active_run", "")).upper():
        errors.append("target_run must equal active_run")
    if data.get("certification_status") not in CERT_STATUSES:
        errors.append(f"certification_status must be one of {sorted(CERT_STATUSES)}")
    if data.get("feature_expansion_allowed") is not False:
        errors.append("feature_expansion_allowed must be false")
    if data.get("boundary_compiler_deferred") not in (True, False):
        errors.append("boundary_compiler_deferred must be a boolean")
    if data.get("runtime_receipt_changes_deferred") not in (True, False):
        errors.append("runtime_receipt_changes_deferred must be a boolean")

    evidence = data.get("evidence")
    if not isinstance(evidence, dict):
        errors.append("evidence must be an object")
        evidence = {}
    for key in REQUIRED_EVIDENCE_KEYS:
        if key not in evidence:
            errors.append(f"evidence.{key} missing")

    # This schema check does not prove execution. Until the release system
    # has an independent source-bound attestation gate, fail closed instead
    # of accepting nonempty log prose as evidence of certification.
    for key in ("build_certified", "package_certified", "extracted_replay_certified"):
        if data.get(key) is True:
            errors.append(f"{key}=true requires independent release attestation (not implemented)")
    if data.get("certification_status") == "certified":
        errors.append("certified status requires independent release attestation (not implemented)")

    # The compatibility view must never carry a stronger claim than the
    # canonical top-level certification status.
    status_view = data.get("status")
    if not isinstance(status_view, dict) or status_view.get("certification") != data.get(
        "certification_status"
    ):
        errors.append("status.certification must mirror certification_status")

    for key in ("build_scope_file", "known_limitations_file"):
        value = data.get(key)
        if isinstance(value, str) and value.strip():
            path = (ROOT / value).resolve()
            if Path(value).is_absolute() or not path.is_relative_to(ROOT) or not path.is_file():
                errors.append(f"{key} must name an existing file inside the AiDENs workspace")

    if str(data.get("active_run", "")).upper() == str(data.get("last_certified_run", "")).upper() and data.get("certification_status") != "certified":
        errors.append("active_run must not equal last_certified_run unless certification_status=certified")

    if errors:
        for e in errors:
            print(f"FAIL: {e}", file=sys.stderr)
        return 2

    print(f"PASS: release ledger schema valid ({LEDGER.relative_to(ROOT)})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
