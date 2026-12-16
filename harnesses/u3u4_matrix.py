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
  u3u4_matrix.py --check-evidence FILE   # validate an evidence manifest (real cells)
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


def evidence_ok(manifest):
    """Minimal evidence schema check. Real PASS requires per-cell evidence."""
    required = {"commit", "binary_sha256", "environment", "command", "exit_code",
                "data_equal", "recovery", "mode"}
    if not isinstance(manifest, dict):
        return False, "manifest must be an object"
    if manifest.get("mode") not in ("real", "isolated_real"):
        return False, "mode must be real or isolated_real for PASS"
    cells = manifest.get("cells")
    if not isinstance(cells, list) or not cells:
        return False, "cells must be a non-empty list"
    for c in cells:
        if not required.issubset(c):
            return False, f"cell missing keys: {required - set(c)}"
        if c["exit_code"] != 0:
            return False, f"cell {c.get('src')}->{c.get('dst')}/{c.get('transport')} exit != 0"
        if c["data_equal"] is not True:
            return False, f"cell {c.get('src')}->{c.get('dst')}/{c.get('transport')} data not equal"
        if c["recovery"] is not True:
            return False, f"cell {c.get('src')}->{c.get('dst')}/{c.get('transport')} not recovered"
        if c.get("new_connection_required") is not True:
            return False, f"cell {c.get('src')}->{c.get('dst')}/{c.get('transport')} not a new connection"
    return True, "ok"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--simulate", action="store_true",
                    help="explicit simulated/plan mode; never a real PASS")
    ap.add_argument("--check-evidence", metavar="FILE")
    args = ap.parse_args()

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