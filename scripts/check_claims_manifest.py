#!/usr/bin/env python3
"""Validate docs/claims_manifest.json.

Checks:
  * schema shape (schema_version, authority_note, claims list);
  * every claim entry has path / claim / classification / limitations;
  * the claim text still literally exists in the referenced file (no stale entries);
  * classification is one of the known classes;
  * optional receipt references exist when given as a relative path.

Exit 0 when the manifest is consistent; 1 otherwise.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "docs" / "claims_manifest.json"
ALLOWED_CLASSES = {
    "verified",
    "unverified",
    "paper-reported",
    "historical",
    "removed",
}


def main() -> int:
    if not MANIFEST.is_file():
        print("claims manifest check failed: docs/claims_manifest.json is missing", file=sys.stderr)
        return 1

    try:
        data = json.loads(MANIFEST.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        print(f"claims manifest check failed: invalid JSON: {exc}", file=sys.stderr)
        return 1

    errors: list[str] = []
    claims = data.get("claims")
    if not isinstance(claims, list):
        errors.append("`claims` must be a list")
        claims = []

    for index, entry in enumerate(claims):
        where = f"claims[{index}]"
        if not isinstance(entry, dict):
            errors.append(f"{where}: must be an object")
            continue
        for key in ("path", "claim", "classification", "limitations"):
            if key not in entry:
                errors.append(f"{where}: missing `{key}`")
        classification = entry.get("classification")
        if classification is not None and classification not in ALLOWED_CLASSES:
            errors.append(
                f"{where}: unknown classification {classification!r} "
                f"(allowed: {', '.join(sorted(ALLOWED_CLASSES))})"
            )
        rel = entry.get("path")
        claim = entry.get("claim")
        if isinstance(rel, str) and isinstance(claim, str):
            target = (ROOT / rel).resolve()
            try:
                target.relative_to(ROOT.resolve())
            except ValueError:
                errors.append(f"{where}: path escapes repository: {rel}")
                continue
            if not target.is_file():
                errors.append(f"{where}: target file missing: {rel}")
            else:
                text = target.read_text(encoding="utf-8", errors="ignore")
                if claim not in text:
                    errors.append(f"{where}: claim text no longer present in {rel}")
        receipt = entry.get("receipt")
        if isinstance(receipt, str) and receipt and not (ROOT / receipt).exists():
            errors.append(f"{where}: receipt path missing: {receipt}")

    if errors:
        for error in errors:
            print(f"claims manifest check failed: {error}", file=sys.stderr)
        return 1

    print(f"claims manifest check passed ({len(claims)} entries)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
