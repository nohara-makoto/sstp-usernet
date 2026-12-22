#!/usr/bin/env python3
"""Independent transfer classifier for upload/download/full-duplex runs.

Usage:
  classify_transfer.py <mode> <client.out> <sink.log|-> <srv.log> <front.log>
                       <metrics.jsonl|-> <expected_size> <client_rc>

mode: upload | download | full

The six judgments are deliberately independent:
  DATA_INTEGRITY  the bytes received so far match the position-dependent pattern
  DATA_COMPLETE   the expected total size was received with matching content
  EOF_RECEIVED    the peer/EOF was observed at the client (combined bidir EOF)
  SESSION_CLOSE   clean client exit, EOF, no abnormal reset/EOF log
  HEARTBEAT       direct engineioxide metrics when available, otherwise inferred
  RESOURCE_CLEANUP server metrics show a clean relay_end/driver_done and no
                  stream/relay error; missing metrics is NOT_MEASURED

NOT_MEASURED / INFERRED / UNKNOWN are never reported as PASS.  Normal modes
are PASS only when all six are PASS; otherwise FAIL (any FAIL) or CONDITIONAL
(the only non-PASS is NOT_MEASURED/UNKNOWN/INFERRED).  keepopen modes use a
separate data-only classification: EOF_RECEIVED/SESSION_CLOSE are reported but
not asserted, and the overall requires DATA_INTEGRITY/DATA_COMPLETE/
HEARTBEAT/RESOURCE_CLEANUP.
"""
import json
import os
import re
import sys


def read_text(path):
    try:
        with open(path, errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def read_jsonl(path):
    if not path or path == "-":
        return []
    try:
        with open(path, errors="replace") as f:
            return [json.loads(line) for line in f if line.startswith("{")]
    except (OSError, ValueError):
        return []


ABNORMAL_NEEDLES = (
    "connection reset",
    "connectionlost",
    "panic",
    "without sending tls close_notify",
    "unexpected eof",
    "early eof",
    "broken pipe",
    "message channel closed",
)
# Harness readiness/pre-connect probes are not transfer data connections.
# Excluding these known probe markers is scoping, not hiding a real data-path
# abnormality: the line and reason are still printed (see derive_scope/abnormal).
PRE_CONNECT_MARKERS = (
    "pre-test",
    "readiness",
    "port ready",
    "socks5_port_ready",
    "prestart",
)


def derive_scope(client):
    """Target connection ids/SIDs from the client log, for scoping the logs."""
    ids = set()
    for m in re.finditer(r"(?:conn(?:ection)?|sid)[^0-9]{0,10}(\d+)", client, re.I):
        ids.add(int(m.group(1)))
    return ids


def abnormal(srv, front, scope_ids):
    """Return [(line, reason)] for abnormal markers inside the target scope.

    A line with a target conn id/SID is 'target'.  A marker line with no target
    id is kept but marked 'unscoped' (the logs may not carry ids) so it is
    visible for review rather than silently dropped.  Known harness
    readiness/pre-connect probe markers are excluded by marker (not by a data
    connection) and reported in the output as pre-connect.
    """
    matched = []
    for line in (srv + "\n" + front).splitlines():
        low = line.lower()
        if not any(n in low for n in ABNORMAL_NEEDLES):
            continue
        if any(m in low for m in PRE_CONNECT_MARKERS):
            matched.append((line, "pre-connect"))
            continue
        if scope_ids and not any(
            f"conn {i}" in line or f"conn={i}" in line
            or f"conn:{i}" in line or f"connection {i}" in line
            or f" sid {i}" in line or f"sid={i}" in line or f"sid:{i}" in line
            for i in scope_ids
        ):
            matched.append((line, "unscoped"))
        else:
            matched.append((line, "target"))
    return matched


def heartbeat(metrics, srv, front, data_complete):
    if not data_complete:
        return "FAIL", "data incomplete"
    if not metrics:
        text = (srv + "\n" + front).lower()
        if "heartbeattimeout" not in text:
            return "INFERRED", "complete transfer, no heartbeat-timeout log"
        return "FAIL", "heartbeat-timeout log"
    # A single hb_ok>0/hb_err=0 record is not PASS.  Use the final counters,
    # all-period hb_err, and distinguish the first Ping from periodic Pong.
    final = metrics[-1]
    all_err = any(m.get("hb_err", 0) > 0 for m in metrics)
    if all_err:
        return "FAIL", "hb_err>0 during the test period"
    if (final.get("hb_ok", 0) > 0 and final.get("hb_err", 0) == 0
            and final.get("pong_cycles", 0) >= 2):
        # pong_cycles includes the first Pong in the engineioxide fork, so
        # >=2 means first+periodic; pong_cycles==1 is first-only/unknown.
        return "PASS", "final counters ok, all-period hb_err=0, periodic pong_cycles>=2"
    if final.get("hb_ok", 0) > 0 and final.get("pong_cycles", 0) == 1:
        return "UNKNOWN", "pong_cycles==1 (first Pong only in fork), periodic not confirmed"
    if final.get("hb_ok", 0) > 0 and final.get("pong_cycles", 0) == 0:
        return "UNKNOWN", "only first Ping observed, no pong_cycles"
    return "UNKNOWN", "metrics present but final counters/periodic not confirmed"


def cleanup(metrics):
    """RESOURCE_CLEANUP: server-side session end/task cleanup evidence.

    PASS only when the metrics contain a clean relay_end (note ok) and
    driver_done and no stream/relay error.  Missing metrics or missing a
    clean end is NOT_MEASURED, never PASS.  Abnormal markers are reported
    separately by the caller; they also fail cleanup when present.
    """
    if not metrics:
        return "NOT_MEASURED", "no server metrics"
    # Scope to the last session_start: the server is persistent across reps,
    # so accumulated rows from earlier reps must not satisfy this rep.
    starts = [i for i, m in enumerate(metrics) if m.get("event") == "session_start"]
    window = metrics[starts[-1]:] if starts else metrics
    errs = [
        m for m in window
        if m.get("event") in ("stream_error", "error")
        or (m.get("event") == "relay_end" and str(m.get("note", "")).startswith("err"))
    ]
    if errs:
        return "FAIL", f"{len(errs)} stream/relay error event(s) in the last session"
    clean_end = any(
        m.get("event") == "relay_end" and m.get("note") == "ok" for m in window
    ) and any(m.get("event") == "driver_done" for m in window)
    if clean_end:
        return "PASS", "last session: relay_end ok + driver_done, no stream/relay error"
    return "NOT_MEASURED", "last session has no clean relay_end/driver_done in metrics"


def main():
    if len(sys.argv) not in (9, 10, 11):
        print(
            "usage: classify_transfer.py MODE CLIENT_OUT SINK_LOG SRV_LOG FRONT_LOG "
            "METRICS_HEARTBEAT SIZE RC [METRICS_CLEANUP [MIN_TS]]"
        )
        return 2
    mode, client_out, sink_log, srv_log, front_log, metrics_path, size_s, rc_s = sys.argv[1:9]
    cleanup_path = sys.argv[9] if len(sys.argv) >= 10 else metrics_path
    min_ts = float(sys.argv[10]) if len(sys.argv) == 11 else None
    mode = mode.lower()
    size = int(size_s)
    rc = int(rc_s)
    KNOWN_MODES = {
        "upload", "download", "full", "full-ab",
        "bidir", "bidir-direct", "bidir-keepopen", "bidir-direct-keepopen",
    }
    if mode not in KNOWN_MODES:
        print("DATA_INTEGRITY=INVALID DATA_COMPLETE=INVALID "
              "EOF_RECEIVED=INVALID SESSION_CLOSE=INVALID HEARTBEAT=INVALID "
              "RESOURCE_CLEANUP=INVALID")
        print("HEARTBEAT_NOTE=unknown mode INVALID")
        print("TRANSFER_CLASSIFICATION=INVALID")
        return 2
    client = read_text(client_out)
    srv = read_text(srv_log)
    front = read_text(front_log)
    metrics = read_jsonl(metrics_path)
    cleanup_metrics = read_jsonl(cleanup_path)

    def row_ts(m):
        v = m.get("ts_ms")
        if v is None:
            v = m.get("ts")
        if v is None:
            return None
        return v / 1000.0 if v > 1e12 else float(v)

    if min_ts is not None:
        cleanup_metrics = [
            m for m in cleanup_metrics
            if row_ts(m) is None or row_ts(m) >= min_ts
        ]
    scope_ids = derive_scope(client)
    eof_note = ""
    print(f"ABNORMAL_SCOPE_IDS={','.join(str(i) for i in sorted(scope_ids)) or 'none'}")

    if mode == "upload":
        sink = read_jsonl(sink_log)
        total = [x for x in sink if x.get("ev") == "total"]
        eof = [x for x in sink if x.get("ev") == "eof"]
        progress = [x for x in sink if x.get("ev") == "progress"]
        mismatch = any(x.get("first_mismatch") is not None for x in sink)
        data_integrity = "PASS" if (not mismatch and (progress or total or eof)) else "FAIL"
        data_complete = (
            "PASS"
            if total
            and total[-1].get("got") == size
            and total[-1].get("match")
            else "FAIL"
        )
        # The sink's total event is authoritative; there is no client-side
        # got=size line for upload, so a missing sink log is NOT_MEASURED.
        if not sink:
            data_integrity = "NOT_MEASURED"
            data_complete = "NOT_MEASURED"
        eof_received = "PASS" if (eof and "UPLOAD_EOF received=True" in client) else "FAIL"
        write_eof_ok = "UPLOAD_WRITE_EOF ok=True" in client
        abn = abnormal(srv, front, scope_ids)
        session_close = (
            "PASS"
            if rc == 0 and eof_received == "PASS" and write_eof_ok
            and not any(r != "pre-connect" for _, r in abn)
            else "FAIL"
        )
        hb, hb_note = heartbeat(metrics, srv, front, data_complete == "PASS")
        # A missing sink log is a harness problem, not a transfer result.
        if not sink:
            data_integrity = "NOT_MEASURED"
            data_complete = "NOT_MEASURED"
            hb = "NOT_MEASURED"
            hb_note = "sink log unavailable"
            data_complete = "NOT_MEASURED"
    else:
        if mode == "download":
            line = [l for l in client.splitlines() if l.startswith("ASYNC_DOWNLOAD ")]
            data_ok = bool(line and "ok=True" in line[-1])
            got = None
            if line:
                for part in line[-1].split():
                    if part.startswith("got="):
                        try:
                            got = int(part.split("=", 1)[1])
                        except ValueError:
                            pass
            data_integrity = "PASS" if data_ok else "FAIL"
            data_complete = "PASS" if data_ok and got == size else "FAIL"
            eof_received = "PASS" if "DOWNLOAD_EOF received=True" in client else "FAIL"
            # download does not half-close the client write; N/A, not measured.
            write_eof_ok = None
        elif mode in ("bidir", "bidir-direct", "bidir-keepopen", "bidir-direct-keepopen"):
            # Independent bidirectional: client sends A / receives B; the true
            # target sends B / validates A.  The target JSONL (sink_log arg)
            # contains manifest_expected, per-connection send/recv/end/fatal.
            trows = read_jsonl(sink_log)
            expected = {}
            for r in trows:
                if r.get("ev") == "manifest_expected":
                    expected = {"a": r.get("file_a_sha"), "b": r.get("file_b_sha")}
                    break
            # Pick the data connection: one with conn_end and both directions
            # at the expected size (ignore probe/zero-byte connections).
            data_conn = None
            for r in trows:
                if r.get("ev") == "conn_end" and r.get("recv_bytes") == size \
                        and r.get("sent_bytes") == size:
                    data_conn = r.get("conn")
                    break
            data_rows = [r for r in trows if r.get("conn") == data_conn] if data_conn is not None else []
            fatal = [r for r in data_rows if r.get("ev") == "conn_fatal"]
            recv_end = [r for r in data_rows if r.get("ev") == "recv_end"]
            send_end = [r for r in data_rows if r.get("ev") == "send_end"]
            a_ok = bool(recv_end and recv_end[-1].get("bytes") == size
                        and recv_end[-1].get("sha256") == expected.get("a")
                        and recv_end[-1].get("first_mismatch") is None
                        and not fatal)
            b_sent = bool(send_end and send_end[-1].get("bytes") == size
                          and send_end[-1].get("sha256") == expected.get("b")
                          and send_end[-1].get("match"))
            line = [l for l in client.splitlines() if l.startswith("ASYNC_BIDIR ")]
            data_ok = bool(line and "ok=True" in line[-1])
            got = got_a = None
            if line:
                for part in line[-1].split():
                    if part.startswith("got="):
                        try: got = int(part.split("=", 1)[1])
                        except ValueError: pass
                    if part.startswith("sent_a_bytes="):
                        try: got_a = int(part.split("=", 1)[1])
                        except ValueError: pass
            data_integrity = "PASS" if (data_ok and a_ok and b_sent and not fatal) else "FAIL"
            data_complete = "PASS" if (data_ok and got == size and got_a == size
                                       and a_ok and b_sent) else "FAIL"
            async_lines = [l for l in client.splitlines() if l.startswith("ASYNC_BIDIR ")]
            async_eof = None
            if async_lines:
                for part in async_lines[-1].split():
                    if part.startswith("eof="):
                        try:
                            async_eof = part.split("=", 1)[1] == "True"
                        except ValueError:
                            async_eof = None
            # The bidir final EOF is the post-grace read EOF (BIDIR_EOF).  The
            # ASYNC_BIDIR eof is the receiver's in-loop eof flag from
            # recv_verify, which stops at the expected size and can be False
            # even when the final post-grace EOF is observed; it is reported
            # separately and is not the final EOF judgment.
            bidir_eof = "BIDIR_EOF received=True" in client
            eof_received = "PASS" if bidir_eof else "FAIL"
            eof_note = (f"final_post_grace_eof={bidir_eof} "
                        f"async_recv_verify_eof={async_eof}")
            write_eof_ok = ("BIDIR_WRITE_EOF ok=True" in client
                          or ("BIDIR_WRITE_EOF ok=None" in client
                              and mode in ("bidir-keepopen", "bidir-direct-keepopen")))
        elif mode == "full-ab":
            line = [l for l in client.splitlines() if l.startswith("ASYNC_FULL_AB ")]
            data_ok = bool(line and "ok=True" in line[-1])
            got = None
            got_a = None
            if line:
                for part in line[-1].split():
                    if part.startswith("got="):
                        try:
                            got = int(part.split("=", 1)[1])
                        except ValueError:
                            pass
                    if part.startswith("got_a="):
                        try:
                            got_a = int(part.split("=", 1)[1])
                        except ValueError:
                            pass
            data_integrity = "PASS" if data_ok else "FAIL"
            data_complete = (
                "PASS"
                if data_ok and got == size and got_a == size
                else "FAIL"
            )
            eof_received = "PASS" if "FULL_AB_EOF received=True" in client else "FAIL"
            write_eof_ok = "FULL_AB_WRITE_EOF ok=True" in client
        elif mode == "full":
            line = [l for l in client.splitlines() if l.startswith("ASYNC_FULL ")]
            data_ok = bool(line and "ok=True" in line[-1])
            got = None
            if line:
                for part in line[-1].split():
                    if part.startswith("got="):
                        try:
                            got = int(part.split("=", 1)[1])
                        except ValueError:
                            pass
            data_integrity = "PASS" if data_ok else "FAIL"
            data_complete = "PASS" if data_ok and got == size else "FAIL"
            eof_received = "PASS" if "FULL_EOF received=True" in client else "FAIL"
            write_eof_ok = "FULL_WRITE_EOF ok=True" in client

        abn = abnormal(srv, front, scope_ids)
        session_close = (
            "PASS"
            if rc == 0
            and eof_received == "PASS"
            and write_eof_ok is not False
            and not any(r != "pre-connect" for _, r in abn)
            else "FAIL"
        )
        hb, hb_note = heartbeat(metrics, srv, front, data_complete == "PASS")

    resource_cleanup, resource_note = cleanup(cleanup_metrics)
    eof_part = f" {eof_note}" if eof_note else ""
    if mode == "upload":
        print(
            f"DATA_INTEGRITY={data_integrity} DATA_COMPLETE={data_complete} "
            f"EOF_RECEIVED={eof_received} SESSION_CLOSE={session_close} "
            f"HEARTBEAT={hb} RESOURCE_CLEANUP={resource_cleanup}"
        )
        print(f"HEARTBEAT_NOTE={hb_note} RESOURCE_CLEANUP_NOTE={resource_note} "
              f"CLIENT_WRITE_EOF={'PASS' if write_eof_ok else 'FAIL'} RC={rc}")
    else:
        print(
            f"DATA_INTEGRITY={data_integrity} DATA_COMPLETE={data_complete} "
            f"EOF_RECEIVED={eof_received} SESSION_CLOSE={session_close} "
            f"HEARTBEAT={hb} RESOURCE_CLEANUP={resource_cleanup}"
        )
        print(f"HEARTBEAT_NOTE={hb_note}{eof_part} "
              f"RESOURCE_CLEANUP_NOTE={resource_note} RC={rc}")
    for line, reason in abn:
        print(f"ABNORMAL_MATCH={reason} {line}")
    if not abn:
        print("ABNORMAL_MATCH=none")

    keepopen = mode in ("bidir-keepopen", "bidir-direct-keepopen")
    if keepopen:
        # keepopen is a data/flow-control specification: EOF/CLOSE are
        # reported but not asserted.  The overall still requires data,
        # heartbeat and resource cleanup to be PASS.
        core = [data_integrity, data_complete, hb, resource_cleanup]
        if any(x == "FAIL" for x in core):
            overall = "FAIL"
        elif all(x == "PASS" for x in core):
            overall = "PASS"
        else:
            overall = "CONDITIONAL"
        print("KEEPOPEN_CLASSIFICATION=DATA_ONLY_EOF_CLOSE_NOT_ASSERTED")
        print(f"KEEPOPEN_EOF_RECEIVED={eof_received} SESSION_CLOSE={session_close}")
    else:
        parts = [data_integrity, data_complete, eof_received, session_close,
                 hb, resource_cleanup]
        if any(x == "FAIL" for x in parts):
            overall = "FAIL"
        elif all(x == "PASS" for x in parts):
            overall = "PASS"
        else:
            overall = "CONDITIONAL"
    print(f"TRANSFER_CLASSIFICATION={overall}")
    return 0 if overall == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())