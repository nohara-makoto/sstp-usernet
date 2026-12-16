#!/usr/bin/env python3
"""U3/U4 test matrix (research).

Defines the independent-new-connection cells for U3 (ABC 6 directions) and
U4 (ABCD 12 directions), TCP/UDP. This script does NOT prove real traffic:
default/--simulate output is a plan/simulation only. Real PASS requires an
evidence manifest with commit/binary SHA/environment/commands/exit codes/data
equality/recovery. Existing connection replies are never counted as new
connections.

Usage:
  u3u4_matrix.py                 # print the matrix/plan
  u3u4_matrix.py --json          # JSON plan
  u3u4_matrix.py --check-evidence FILE   # validate a real/isolated_real evidence manifest
  u3u4_matrix.py --selftest      # self-test coverage/duplicate/simulated rejection
"""
import argparse
import json
import sys
from itertools import product

U3_DIRECTIONS = [("A", "B"), ("A", "C"), ("B", "A"), ("B", "C"), ("C", "A"), ("C", "B")]
U4_DIRECTIONS = [
    ("A", "B"), ("A", "C"), ("A", "D"),
    ("B", "A"), ("B", "C"), ("B", "D"),
    ("C", "A"), ("C", "B"), ("C", "D"),
    ("D", "A"), ("D", "B"), ("D", "C"),
]
TRANSPORTS = ["TCP", "UDP"]


def cells(directions):
    return [{"src": s, "dst": d, "transport": t, "new_connection_required": True}
            for s, d in directions for t in TRANSPORTS]


def matrix():
    return {
        "U3": {"description": "Alice(SSTP1)/Bob(SSTP2)/Charlie(WSTP TUN) 6 directions",
               "directions": U3_DIRECTIONS, "cells": cells(U3_DIRECTIONS)},
        "U4": {"description": "ABCD 12 directions incl. Dave(VXLAN)",
               "directions": U4_DIRECTIONS, "cells": cells(U4_DIRECTIONS)},
    }


def expected_cells(phase):
    return {(c["src"], c["dst"], c["transport"]) for c in matrix()[phase]["cells"]}


def evidence_ok(manifest):
    """Validate a real/isolated_real evidence manifest with full coverage.

    PASS requires every cell of the requested phase exactly once, exit 0,
    data equal, recovery true, and a new connection. Simulated/plan manifests
    and partial/duplicate manifests are rejected.
    """
    manifest_required = {"phase", "commit", "binary_sha256", "environment",
                        "command", "mode"}
    cell_required = {"commit", "binary_sha256", "environment", "command",
                     "exit_code", "data_equal", "recovery",
                     "new_connection_required"}
    if not isinstance(manifest, dict):
        return False, "manifest must be an object"
    phase = manifest.get("phase")
    if phase not in ("U3", "U4"):
        return False, "phase must be U3 or U4"
    if not manifest_required.issubset(manifest):
        return False, f"manifest missing keys: {manifest_required - set(manifest)}"
    if manifest.get("mode") not in ("real", "isolated_real"):
        return False, "mode must be real or isolated_real for PASS"
    cells = manifest.get("cells")
    if not isinstance(cells, list) or not cells:
        return False, "cells must be a non-empty list"
    seen = set()
    for c in cells:
        if not cell_required.issubset(c):
            return False, f"cell missing keys: {cell_required - set(c)}"
        key = (c.get("src"), c.get("dst"), c.get("transport"))
        if key in seen:
            return False, f"duplicate cell {key}"
        seen.add(key)
        if c["exit_code"] != 0:
            return False, f"cell {key} exit != 0"
        if c["data_equal"] is not True:
            return False, f"cell {key} data not equal"
        if c["recovery"] is not True:
            return False, f"cell {key} not recovered"
        if c.get("new_connection_required") is not True:
            return False, f"cell {key} not a new connection"
    missing = expected_cells(phase) - seen
    extra = seen - expected_cells(phase)
    if missing:
        return False, f"missing cells: {sorted(missing)}"
    if extra:
        return False, f"unexpected cells: {sorted(extra)}"
    return True, "ok"


def _manifest(phase, mode="real", drop=None, duplicate=False):
    cells = []
    for c in matrix()[phase]["cells"]:
        key = (c["src"], c["dst"], c["transport"])
        if drop is not None and key == drop:
            continue
        cells.append({
            **c,
            "commit": "0" * 40,
            "binary_sha256": "0" * 64,
            "environment": "selftest",
            "command": "selftest",
            "exit_code": 0,
            "data_equal": True,
            "recovery": True,
            "new_connection_required": True,
        })
    if duplicate and cells:
        cells.append(dict(cells[0]))
    return {
        "phase": phase,
        "mode": mode,
        "commit": "0" * 40,
        "binary_sha256": "0" * 64,
        "environment": "selftest",
        "command": "selftest",
        "cells": cells,
    }


def selftest():
    drop = next(iter(expected_cells("U3")))
    cases = [
        ("U3 real full coverage", _manifest("U3"), True),
        ("U3 simulated/plan rejected", _manifest("U3", mode="simulated"), False),
        ("U3 partial coverage rejected", _manifest("U3", drop=drop), False),
        ("U3 duplicate rejected", _manifest("U3", duplicate=True), False),
        ("U4 real full coverage", _manifest("U4"), True),
    ]
    ok = True
    for name, manifest, expected in cases:
        actual, detail = evidence_ok(manifest)
        passed = actual is expected
        ok = ok and passed
        print(f"{'PASS' if passed else 'FAIL'}: {name} "
              f"(expected={expected}, got={actual}: {detail})")
    return 0 if ok else 1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--simulate", action="store_true",
                    help="explicit simulated/plan mode; never a real PASS")
    ap.add_argument("--check-evidence", metavar="FILE")
    ap.add_argument("--selftest", action="store_true",
                    help="self-test evidence coverage/duplicate/simulated rejection")
    args = ap.parse_args()

    if args.selftest:
        return selftest()

    if args.check_evidence:
        try:
            with open(args.check_evidence, encoding="utf-8") as f:
                manifest = json.load(f)
        except Exception as e:
            print(f"FAIL: cannot read evidence: {e}")
            return 2
        ok, detail = evidence_ok(manifest)
        print("PASS" if ok else "FAIL", detail)
        return 0 if ok else 1

    m = matrix()
    if args.json:
        print(json.dumps(m, ensure_ascii=False, indent=2))
        return 0

    print("U3/U4 research matrix (plan/simulation; not real PASS)")
    print("U3 6 directions x TCP/UDP = 12 cells; U4 12 directions x TCP/UDP = 24 cells")
    for phase in ("U3", "U4"):
        print(f"\n[{phase}] {m[phase]['description']}")
        for c in m[phase]["cells"]:
            print(f"  {c['src']}->{c['dst']} {c['transport']}: new connection required")
    if args.simulate:
        print("\n--simulate: simulated/plan only; do not report as real PASS.")
    else:
        print("\nReal verification requires --check-evidence with a real/isolated_real manifest.")
    return 0


if __name__ == "__main__":
    sys.exit(main())