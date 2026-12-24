"""Run ten independent half-close checks plus one Engine.IO-close-first probe."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import time


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("output", type=Path)
    ap.add_argument("--manifest", type=Path, required=True)
    args = ap.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    cmd = ["cargo", "test", "--offline", "--manifest-path", str(args.manifest.resolve(strict=True)),
           "-p", "wstp-experimental", "--features", "x3m,yamux-poc,client-bin", "--lib",
           "r408_ws_half_close", "--", "--ignored", "--nocapture"]
    rows = []
    for num in range(1, 12):
        extra = num == 11
        name = "EIO_FIRST" if extra else f"H{num:02}"
        env = dict(os.environ, WSTP_GC_CLIENT_TRACE="1", WSTP_EXPLICIT_WS_DISCONNECT="1",
                   WSTP_WS_REPLY_WAIT="1", R408_EIO_FIRST=str(int(extra)))
        started = time.monotonic()
        try:
            run = subprocess.run(cmd, env=env, timeout=180, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, text=True, errors="replace")
            rc, out = run.returncode, run.stdout
        except subprocess.TimeoutExpired:
            rc, out = 124, ""
        events = re.findall(r"(?:CC|WD) sid=r408half event=(\w+)", out)
        marker = "R408_HALF_CLOSE reverse_bytes=262144 match=true peer_close=true" in out
        passed = (rc == 0 and marker and "test result: ok. 1 passed;" in out
                  and all(events.count(k) == 1 for k in ("DISCONNECT", "WS_SEND_OK", "WS_WAIT_RX", "OK"))
                  and events.count("WS_AFTER_EIO") == int(extra) and "DISCONNECT_SKIP" not in events)
        row = dict(trial=name, rc=rc, seconds=round(time.monotonic()-started, 6),
                   reverse_bytes=262144 if marker else None, content_match=marker,
                   peer_close=marker, late_write_rejected=marker, events=events, passed=passed)
        (args.output / (name + ".json")).write_text(json.dumps(row, indent=2) + "\n")
        print(name, rc, passed, flush=True)
        if not passed:
            print(out[-2500:])
        rows.append(row)
    summary = dict(planned=10, passed=sum(r["passed"] for r in rows[:10]),
                   eio_first=rows[-1]["passed"])
    (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    if not all(r["passed"] for r in rows):
        raise SystemExit("Half-close or EIO_FIRST failed; preserve the evidence")


if __name__ == "__main__":
    main()
