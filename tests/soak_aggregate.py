#!/usr/bin/env python3
"""Aggregate a soak-local.sh evidence directory into a markdown summary.

Usage:
  python3 tests/soak_aggregate.py <soak-results-dir> [--out FILE] [--archive DIR]

Computes: elapsed time, TLS probe cycles (ok/fail), RSS min/max/start/end,
FD and thread series summaries, session churn counts (from churn.log),
and serve-log error/warn counts. `--archive DIR` copies the raw evidence
logs and the summary into DIR for permanent keeping.
"""
import argparse
import datetime as dt
import re
import shutil
import sys
from pathlib import Path

TS_RE = re.compile(r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}[+-]\d{2}:\d{2})")
SAMPLE_RE = re.compile(r"sample rss_kb=(\d+) threads=(\d+) fds=(\d+)")
SUMMARY_RE = re.compile(
    r"SUMMARY cycles=(\d+) tls_ok=(\d+) tls_fail=(\d+) duration_sec=(\d+)(?: infra_fail=(\d+))?"
)
DISK_RE = re.compile(r"disk_avail_kb=(\d+)")


def parse_ts(line):
    m = TS_RE.match(line)
    return dt.datetime.fromisoformat(m.group(1)) if m else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("results_dir")
    ap.add_argument("--out")
    ap.add_argument("--archive")
    args = ap.parse_args()
    d = Path(args.results_dir)
    evidence = d / "evidence.log"
    if not evidence.is_file():
        print(f"evidence.log not found in {d}", file=sys.stderr)
        return 1
    lines = evidence.read_text(errors="replace").splitlines()

    samples = []  # (ts, rss_kb, threads, fds)
    tls_fail_lines = 0
    summary = None
    first_ts = last_ts = None
    for line in lines:
        ts = parse_ts(line)
        if ts:
            first_ts = first_ts or ts
            last_ts = ts
        m = SAMPLE_RE.search(line)
        if m:
            samples.append((ts, int(m.group(1)), int(m.group(2)), int(m.group(3))))
        if "FAIL tls probe" in line:
            tls_fail_lines += 1
        ms = SUMMARY_RE.search(line)
        if ms:
            summary = tuple(int(x) if x else 0 for x in ms.groups())

    churn = d / "churn.log"
    churn_text = churn.read_text(errors="replace") if churn.is_file() else ""
    sessions_connected = len(re.findall(r"MEASURE_HOLD connected", churn_text))
    ready_cycles = len(re.findall(r"MEASURE_READY sessions=", churn_text))

    serve_log = d / "serve.log"
    serve_text = serve_log.read_text(errors="replace") if serve_log.is_file() else ""
    warn_n = serve_text.count("WARN")
    error_n = serve_text.count("ERROR")

    identity = (d / "binary-identity.txt").read_text().strip() if (d / "binary-identity.txt").is_file() else "(missing)"

    completed = summary is not None
    elapsed = (last_ts - first_ts).total_seconds() if first_ts and last_ts else 0
    rss = [s[1] for s in samples]
    fds = [s[3] for s in samples]
    threads = sorted({s[2] for s in samples})

    out = []
    out.append(f"# Soak aggregate ({'FINAL' if completed else 'INTERIM'}): {d.name}")
    out.append("")
    out.append(f"- first_evidence: {first_ts.isoformat() if first_ts else 'unknown'}")
    out.append(f"- last_evidence: {last_ts.isoformat() if last_ts else 'unknown'}")
    out.append(f"- elapsed_sec_observed: {int(elapsed)}")
    if summary:
        out.append(f"- cycles={summary[0]} tls_ok={summary[1]} tls_fail={summary[2]} duration_sec={summary[3]} infra_fail={summary[4] if len(summary) > 4 else 0}")
    else:
        out.append(f"- cycles: (in progress) tls_fail_lines={tls_fail_lines}")
    if rss:
        out.append(f"- rss_kb start={rss[0]} min={min(rss)} max={max(rss)} end={rss[-1]} samples={len(rss)}")
    if fds:
        out.append(f"- fds start={fds[0]} min={min(fds)} max={max(fds)} end={fds[-1]}")
    out.append(f"- threads values={threads}")
    out.append(f"- churn sessions_connected={sessions_connected} hold_cycles={ready_cycles}")
    out.append(f"- serve_log warn_lines={warn_n} error_lines={error_n}")
    out.append(f"- abnormal_termination: {'no (SUMMARY recorded)' if completed else 'not yet (interim)'}")
    out.append("")
    out.append("## Binary identity")
    out.append("")
    out.append("```text")
    out.append(identity)
    out.append("```")
    text = "\n".join(out) + "\n"
    print(text)
    if args.archive:
        dest = Path(args.archive)
        dest.mkdir(parents=True, exist_ok=True)
        for name in ("evidence.log", "churn.log", "serve.log", "binary-identity.txt"):
            src = d / name
            if src.is_file():
                shutil.copy2(src, dest / name)
        (dest / "summary.md").write_text(text)
        print(f"archived to {dest}", file=sys.stderr)
    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
