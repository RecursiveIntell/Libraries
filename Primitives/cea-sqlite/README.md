# cea-sqlite

> **Upgrading from 0.1.0:** 0.2.0 is a new release line. Treat it as not API-compatible with 0.1.0; some public types, or types re-used from other workspace crates, may have changed.

## Role
SQLite implementation of the cea-store contract

## Snapshot position
- Path: `Primitives/cea-sqlite`
- Position: **Excluded**
- Plane: **Supporting crate**
- Snapshot status: **Critical dependency**

## What this crate is for
This package belongs to the [Primitives workspace](../Cargo.toml). For current repository guidance, see the [Primitives overview](../README.md), [Libraries support profile](../../SUPPORT_PROFILE.md), and [documentation index](../../docs/README.md). The snapshot labels below are not a current build certification.

This crate currently serves low-frequency evaluation persistence. It is not part of the supported-core default-members bar, and it is not claimed as a hot-path pooled store on the shipped root surface.

## Non-negotiables
- Keep this crate aligned with the canonical authority map.
- Do not let local convenience APIs become de facto truth surfaces.
- Add or update tests when crossing a semantic seam.
- Prefer explicit versioned contracts over drift-by-example.

## Current proof posture
This snapshot review was static. Treat this crate as **not build-certified from this pack alone** until the relevant Rust gates are re-run in a toolchain-backed environment.
