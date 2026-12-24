#!/usr/bin/env python3
"""R40.2 local WS comparison. Run: python3 scripts/r40_gc.py DIR --run ABCDEF --bin PATH
Replay: python3 scripts/r40_gc.py DIR. Each trial uses an isolated server.
"""
import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
from collections import Counter

CASES = dict(A=(0, 10), B=(20, 5), C=(20, 10), D=(20, 30), E=(20, 60), F=(60, 90))
SIZE = 67108864
REQUIRED = "SESSION OUTBOUND_START START CLOSE_ENQUEUED WRITER_CLOSE_RECEIVED FINAL_FLUSH_START FINAL_FLUSH_OK ACK_SENT ACK_RECEIVED OK RESULT_OK".split()


def fields(line):
    return dict(re.findall(r"(?:^|\s)(\w+)=([^\s]+)", line))


def trial(binary, pause, deadline):
    env = dict(os.environ, WSTP_FIXTURE_ROOT=str(Path.cwd()), MODE="client", SIZE=str(SIZE), REPS="1", TMO="180",
               R39_RCVBUF="8388608", PAUSE=str(pause), BIN=str(binary),
               WSTP_GC_DEADLINE_SEC=str(deadline))
    proc = subprocess.run(["bash", "wstp/tests/p3_pause_r39.sh"], env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, errors="replace")
    out = proc.stdout.splitlines()
    header = next((fields(s) for s in out if s.startswith("P3_RUN=")), {})
    evidence = dict(rc=proc.returncode, events=[], client=[], header=header,
                    status=[s for s in out if s.startswith(("P3_REP ", "P3_DONE ", "P3_FULL_READY_FAIL", "P3_READY_FAIL"))])
    if "P3_RUN" not in header:
        return evidence
    state = Path(header["P3_RUN"]) / "state"
    try:
        evidence["client"] = [s for s in (state / "client-r1.out").read_text(errors="replace").splitlines()
                              if s.startswith("ASYNC_BIDIR ")]
        offset = int((state / "gc-offset-1").read_text())
        with (state / "server.out").open("rb") as f:
            f.seek(offset)
            evidence["events"] = [s.decode(errors="replace").strip() for s in f if s.startswith(b"GC sid=")]
    except (OSError, ValueError) as exc:
        evidence["capture_error"] = str(exc)
    return evidence


def classify(run, data):
    pause, deadline = CASES[run[0]]
    header = data.get("header", {})
    valid = all(header.get(k) == v for k, v in
                dict(SIZE=str(SIZE), PAUSE=str(pause), MODE="client", REPS="1").items())
    client = data.get("client", [])
    c = fields(client[0]) if len(client) == 1 else {}
    sha = c.get("sha256", "")
    transfer = bool(valid and c.get("ok") == "True" and c.get("got") == c.get("size") == str(SIZE)
                    and re.fullmatch("[0-9a-f]{64}", sha) and sha == c.get("expected_sha256"))
    events = [fields(s) for s in data.get("events", [])]
    sessions = [e for e in events if e.get("event") == "GC_SESSION"]
    sid = sessions[0].get("sid", "") if len(sessions) == 1 else ""
    group = [e for e in events if sid and e.get("sid") == sid]
    counts = Counter(e.get("event", "").removeprefix("GC_") for e in group)
    missing = [k for k in REQUIRED if counts[k] != 1]
    reason = next((e.get("reason", "RESULT_ERR") for e in group if e.get("event") == "GC_RESULT_ERR"), "")
    elapsed = next((e.get("elapsed_us", "") for e in group if e.get("event") == "GC_RESULT_OK"), "")
    if not valid or not sid or sessions[0].get("deadline_s") != str(deadline):
        result = "UNMEASURED"
    elif counts["OUTBOUND_TIMEOUT"]:
        result = "OUTBOUND_TIMEOUT"
    elif reason:
        result = reason
    elif any(k.endswith(("_ERROR", "_MISSING", "_TIMEOUT", "_ERR", "_CLOSING")) for k in counts):
        result = "EVENT_ERROR"
    elif missing or not elapsed.isdigit():
        result = "UNMEASURED"
    else:
        result = "OK"
    return dict(run=run, pause=pause, deadline=deadline, sid=sid, sessions=len(sessions),
                rc=data.get("rc"), got=c.get("got"), sha=sha, expected=c.get("expected_sha256"),
                transfer_ok=transfer, gc=result, elapsed_us=elapsed, missing_or_duplicate=" ".join(missing),
                **{k: counts[k] for k in REQUIRED})


def summarize(root, plan):
    rows, summary = [], {}
    for case in plan["cases"]:
        group = []
        for i in range(1, plan["reps"] + 1):
            run = f"{case}{i:02}"
            path = root / (run + ".json")
            group.append(classify(run, json.loads(path.read_text()) if path.exists() else {}))
        rows.extend(group)
        times = [int(r["elapsed_us"]) for r in group if r["gc"] == "OK"]
        n = len(group)
        summary[case] = dict(planned=n, transfer_ok=sum(r["transfer_ok"] for r in group),
                             gc_ok=len(times), gc_pct=round(100 * len(times) / n, 2),
                             outcomes=dict(Counter(r["gc"] for r in group)),
                             harness_ok=sum(r["rc"] == 0 for r in group),
                             median_gc_us=statistics.median(times) if times else None)
    with (root / "results.csv").open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=list(rows[0]))
        writer.writeheader()
        writer.writerows(rows)
    report = json.dumps(summary, indent=2, sort_keys=True)
    (root / "summary.json").write_text(report + "\n")
    print(report)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("dir", type=Path)
    ap.add_argument("--run", help="case letters, e.g. C or ABCDEF")
    ap.add_argument("--reps", type=int, default=12)
    ap.add_argument("--bin", type=Path)
    args = ap.parse_args()
    root = args.dir
    manifest = root / "plan.json"
    if args.run:
        if not args.bin or args.reps < 1 or not set(args.run) <= CASES.keys() or len(set(args.run)) != len(args.run):
            ap.error("Use --bin PATH, unique case letters A-F and positive --reps")
        binary = args.bin.resolve(strict=True)
        digest = hashlib.sha256(binary.read_bytes()).hexdigest()
        root.mkdir(parents=True, exist_ok=False)
        plan = dict(cases=args.run, reps=args.reps, binary_sha256=digest, mode="client",
                    size=SIZE, rcvbuf=8388608, matrix=CASES)
        manifest.write_text(json.dumps(plan, indent=2) + "\n")
        for i in range(1, args.reps + 1):
            for case in args.run:
                run = f"{case}{i:02}"
                print(run, flush=True)
                if hashlib.sha256(binary.read_bytes()).hexdigest() != digest:
                    raise SystemExit("Binary changed; stopped")
                data = trial(binary, *CASES[case])
                (root / (run + ".json")).write_text(json.dumps(data, indent=2) + "\n")
                print(classify(run, data)["gc"], flush=True)
    summarize(root, json.loads(manifest.read_text()))


if __name__ == "__main__":
    main()
