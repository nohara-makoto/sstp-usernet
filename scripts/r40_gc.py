#!/usr/bin/env python3
"""R40.9 local WS comparison. Run: python3 scripts/r40_gc.py DIR --run A --reps 50 --bin PATH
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

CASES = dict(A=(0, 10), B=(20, 5), C=(20, 10), D=(20, 30), E=(20, 60), F=(60, 90), G=(0, 10), H=(0, 10), I=(660, 10))
SIZE = 67108864
SIZES = {k: {"G": 1 << 30, "H": 2 << 30}.get(k, SIZE) for k in CASES}
REQUIRED = "SESSION OUTBOUND_START START CLOSE_ENQUEUED WRITER_CLOSE_RECEIVED FINAL_FLUSH_START FINAL_FLUSH_OK ACK_SENT ACK_RECEIVED OK RESULT_OK".split()


def fields(line):
    return dict(re.findall(r"(?:^|\s)(\w+)=([^\s]+)", line))


def trial(binary, pause, deadline, size=SIZE):
    env = dict(os.environ, WSTP_FIXTURE_ROOT=str(Path.cwd()), WSTP_GC_CLIENT_TRACE="1", WSTP_EXPLICIT_WS_DISCONNECT="1", WSTP_WS_REPLY_WAIT="1", MODE="client", SIZE=str(size), REPS="1", TMO=str(max(180, pause + 300, 900 if size > SIZE else 0)),
               R39_RCVBUF="8388608", PAUSE=str(pause), BIN=str(binary),
               WSTP_GC_DEADLINE_SEC=str(deadline))
    env.pop("R409_SOAK_DIR", None)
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
    try:
        with (state / "front.out").open(errors="replace") as f:
            evidence["front"] = [line.strip() for line in f if line.startswith(("CC sid=", "WD sid="))]
    except OSError as exc:
        evidence["front_error"] = type(exc).__name__
    # The target sees readiness connections too. Require exactly one full upload.
    try:
        with (state / "target-r1.json").open() as trace:
            evidence["target"] = [
                {k: e.get(k) for k in ("bytes", "sha256", "expected_sha256", "match")}
                for e in map(json.loads, trace)
                if e.get("ev") == "recv_end" and e.get("bytes") == size]
    except (OSError, ValueError) as exc:
        evidence["target_error"] = type(exc).__name__
    return evidence


def lifecycle(group, outcome):
    """Only events strictly before the deadline can explain a timeout."""
    entries = [(e.get("event", "").removeprefix("GC_"), e) for e in group]
    names = [k for k, _ in entries]
    stamps = [e.get("mono_ns", "") for _, e in entries]
    clock = bool(stamps) and all(x.isdigit() for x in stamps)
    clock = clock and list(map(int, stamps)) == sorted(map(int, stamps))
    def state(key):
        return next((e for k, e in entries if k == key), {})
    def when(key):
        return state(key).get("mono_ns", "")
    def before(key):
        if not clock or names.count("ACK_DEADLINE") != 1 or not when(key):
            return None
        delta = int(when(key)) - int(when("ACK_DEADLINE"))
        return delta < 0 if delta else None

    stop = "UNKNOWN"
    held = state("TIMEOUT_STATE").get("sender_held", "unknown")
    if outcome == "DrainTimeout" and clock and names.count("ACK_DEADLINE") == 1:
        prior = names[:names.index("ACK_DEADLINE")]
        stop = next((name for name in (
            "ACK_SENT", "FINAL_FLUSH_OK", "FINAL_FLUSH_START", "BATCH_FLUSH_OK",
            "BATCH_FLUSH_START", "WRITER_CLOSE_RECEIVED", "CLOSE_ENQUEUED", "START"
        ) if name in prior), "UNKNOWN")
    exits = ["WRITER_CANCELLED", "WRITER_EXIT_ERR", "WRITER_EXIT_OK", "WRITER_DROP"]
    exited = next((k for k in names if k in exits and before(k)), "NOT_OBSERVED")
    read = state("TRANSPORT_READ_ERR")
    phase = "NOT_OBSERVED"
    if read:
        phase = "UNKNOWN"
        if clock and names.count("TRANSPORT_READ_ERR") == 1:
            if not when("ACK_RECEIVED"):
                phase = "NO_ACK"
            else:
                diff = int(when("TRANSPORT_READ_ERR")) - int(when("ACK_RECEIVED"))
                phase = "POST_ACK" if diff > 0 else "PRE_ACK" if diff < 0 else "TIED"
    return dict(writer_revision=state("WRITER_START").get("revision", "UNKNOWN"),
                read_kind=read.get("kind", "UNTYPED" if read else "NONE"),
                io_kind=read.get("io_kind", ""), os_code=read.get("os_code", ""),
                read_phase=phase, writer_error_kind=state("WRITER_EXIT_ERR").get("kind", ""),
                stop_phase=state("STOP").get("phase", ""), stop_cause=state("STOP").get("cause", ""),
                writer_cancelled="WRITER_CANCELLED" in names,
                writer_error="WRITER_EXIT_ERR" in names,
                clock_valid=clock, timeout_last_stage=stop, pre_deadline_exit=exited,
                sender_held=held, cancelled_at_sample=state("TIMEOUT_STATE").get("cancelled", ""),
                tx_closed_at_sample=state("TIMEOUT_STATE").get("tx_closed", ""),
                close_reason=state("CLOSE_SESSION").get("reason", ""),
                peer_close_before_deadline=before("TRANSPORT_PEER_CLOSE"),
                writer_started="WRITER_START" in names, writer_dropped="WRITER_DROP" in names,
                rx_dropped="INTERNAL_RX_DROP" in names, sender_dropped="ACK_SENDER_DROP" in names,
                pump_closed=any(k in names for k in ("PUMP_SOCKET_CLOSED", "PUMP_EMIT_CLOSED")),
                timeline=" ".join(f"{k}@{v}" for k, v in zip(names, stamps)))


CLIENT_EVENTS = ("WS_AFTER_EIO WS_LATE_DATA DISCONNECT DISCONNECT_SKIP EIO_CLOSE_RX WS_CLOSE_CALL WS_SEND_START "
                 "WS_SEND_OK WS_SEND_ERR WS_SINK_OK WS_SINK_ERR WS_CLOSE_RX WS_READ_ERR "
                 "WS_EOF WS_WAIT_START WS_WAIT_RX WS_WAIT_EOF WS_WAIT_ERR WS_WAIT_TIMEOUT CLIENT_LAST_DROP WS_LAST_DROP").split()


def disconnect_trace(lines, sid):
    records = [fields(line) for line in lines if line.startswith("WD sid=")]
    seq = [e.get("event", "") for e in records
           if sid and e.get("sid") == sid and e.get("revision") in ("R40.6", "R40.7", "R40.8", "R40.9")]
    armed = seq[:1] == ["ARMED"] and seq.count("ARMED") == 1
    if not armed:
        result = "UNMEASURED"
    elif seq == ["ARMED"]:
        result = "NO_START"
    elif seq == ["ARMED", "DRAIN_FAILED"]:
        result = "DRAIN_FAILED"
    elif seq == ["ARMED", "START"]:
        result = "INCOMPLETE"
    elif len(seq) == 3 and seq[1] == "START" and seq[2] in ("OK", "ERR", "TIMEOUT"):
        result = seq[2]
    else:
        result = "INVALID"
    revisions = {e.get("revision") for e in records if sid and e.get("sid") == sid}
    return dict(wd_revision=next(iter(revisions)) if len(revisions) == 1 else "UNKNOWN",
                disconnect_armed=armed, disconnect_result=result, disconnect_calls=seq.count("START"))


def close_trace(lines, sid, group):
    # Only compare monotonic timestamps within the front process.
    front = [fields(line) for line in lines if line.startswith("CC sid=")]
    front = [e for e in front if sid and e.get("sid") == sid]
    counts = Counter(e.get("event") for e in front)
    stamps = [e.get("mono_ns", "") for e in front]
    valid = (counts["WS_BOUND"] == 1 and front[0].get("event") == "WS_BOUND"
             and front[0].get("revision") in ("R40.5", "R40.7", "R40.8")
             and all(t.isdecimal() for t in stamps)
             and list(map(int, stamps)) == sorted(map(int, stamps)))
    server = any(e.get("event") == "GC_TRANSPORT_PEER_CLOSE" and e.get("kind") == "ws"
                 for e in group)
    client = bool(counts["WS_CLOSE_RX"])
    observed = ("BOTH" if server and client else "SERVER_ONLY" if server else
                "CLIENT_ONLY" if client else "NEITHER")
    send = next((k for k in ("WS_SEND_ERR", "WS_SEND_OK", "WS_SEND_START", "WS_CLOSE_CALL",
                             "DISCONNECT_SKIP", "DISCONNECT") if counts[k]),
                "DROP_NO_CALL" if counts["WS_LAST_DROP"] else "NO_CALL_IN_TRACE")
    wait = [e.get("event") for e in front if e.get("event", "").startswith("WS_WAIT_")]
    if not valid:
        status = "UNMEASURED"
    elif not wait:
        status = "NOT_STARTED"
    elif wait == ["WS_WAIT_START"]:
        status = "INCOMPLETE"
    elif (len(wait) == 2 and wait[0] == "WS_WAIT_START"
          and wait[1] in ("WS_WAIT_RX", "WS_WAIT_ERR", "WS_WAIT_TIMEOUT", "WS_WAIT_EOF")
          and (wait[1] != "WS_WAIT_RX" or client)):
        status = wait[1][8:]
    else:
        status = "INVALID"
    times = [int(e["mono_ns"]) for e in front if valid and e.get("event", "").startswith("WS_WAIT_")]
    wait_us = (times[1] - times[0]) // 1000 if len(times) == 2 and status != "INVALID" else None
    detail = next((e for e in front if e.get("event") == "WS_REPLY_ERROR"), {})
    return dict(reply_error=detail.get("kind", ""), reply_io=detail.get("io_kind", ""),
                reply_os=detail.get("os_code", ""), reply_wait_us=wait_us, client_revision=front[0].get("revision") if valid else "UNKNOWN",
                reply_wait=status, **disconnect_trace(lines, sid), client_bound=valid, server_ws_rx=server,
                ws_rx=observed if valid else "UNMEASURED",
                explicit_close=send if valid else "UNMEASURED",
                **{k: counts[k] for k in CLIENT_EVENTS})


def server_close(group, result):
    # Compare only server timestamps. A peer Close does not prove FIFO drain.
    def matches(name):
        return [e for e in group if e.get("event") == "GC_" + name]
    def stage(name):
        terminals = [e for e in group if e.get("event") in
                     ("GC_WS_" + name + "_OK", "GC_WS_" + name + "_ERR")]
        if len(terminals) > 1:
            return "INVALID"
        if terminals:
            e = terminals[0]
            return "OK" if e["event"].endswith("_OK") else "ERR_" + e.get("kind", "UNKNOWN")
        if not matches("WS_" + name + "_START"):
            return "NOT_OBSERVED"
        return "TIMEOUT" if matches("WS_CLOSE_TIMEOUT") else "INCOMPLETE"
    peer = [e for e in matches("TRANSPORT_PEER_CLOSE") if e.get("kind") == "ws"]
    ack = matches("ACK_RECEIVED")
    if not peer:
        order = "NO_PEER_OBSERVED"
    elif not ack:
        order = "PEER_NO_ACK"
    else:
        a, b = peer[0].get("mono_ns", ""), ack[0].get("mono_ns", "")
        order = ("UNKNOWN" if not (a.isdigit() and b.isdigit()) or int(a) == int(b)
                 else "PEER_BEFORE_ACK" if int(a) < int(b) else "ACK_BEFORE_PEER")
    return dict(peer_order=order, peer_gc=order + "/" + result,
                server_flush=stage("FLUSH"), server_close=stage("CLOSE"),
                server_close_timeout=bool(matches("WS_CLOSE_TIMEOUT")))


def fifo_snapshot(group):
    ends = [e for e in group if e.get("event") == "GC_FIFO_END"]
    keys = ("queued", "pending", "markers", "uncertain")
    end = ends[0] if len(ends) == 1 else {}
    vals = {k: int(end[k]) if end.get(k, "").isdigit() else None for k in keys}
    if None in vals.values():
        state = "UNKNOWN"
    elif vals["queued"]:
        state = "QUEUED_DATA"
    elif vals["pending"]:
        state = "FLUSH_UNCONFIRMED"
    elif vals["uncertain"]:
        state = "UNKNOWN"
    else:
        state = "NO_DATA_OBSERVED"
    return dict(fifo_state=state, **{"fifo_" + k: v for k, v in vals.items()})


def session_result(r):
    # Strict observed outcome, not a proof of remote delivery or close initiator.
    if not r["transfer_ok"] or r["rc"] != 0:
        return "TRANSFER_OR_HARNESS_FAILED"
    if r["fifo_state"] in ("QUEUED_DATA", "FLUSH_UNCONFIRMED") or r["late_data"]:
        return "DATA_AT_RISK"
    if r["fifo_state"] == "UNKNOWN" or r["ws_rx"] == "UNMEASURED":
        return "UNMEASURED"
    if r["server_close_timeout"] or r["tail_timeout"] or "TIMEOUT" in (r["disconnect_result"], r["reply_wait"]):
        return "CLOSE_TIMEOUT"
    if (r["ws_rx"] != "BOTH" or r["reply_wait"] != "RX" or r["disconnect_result"] != "OK"
            or r["server_flush"] != "OK" or r["server_close"] != "OK"
            or r["read_kind"] != "NONE" or r["tail_error"] or r["writer_error"]
            or r["WS_SEND_OK"] != 1 or r["WS_SINK_OK"] != 1 or r["WS_CLOSE_RX"] != 1
            or r["DISCONNECT"] != 1 or r["DISCONNECT_SKIP"] or r["WS_SEND_ERR"] or r["WS_SINK_ERR"]):
        return "CLOSE_INCOMPLETE_OR_ERROR"
    if r["gc"] == "OK":
        return "GC_AND_WS_OK"
    if r["gc"] in ("TransportCancelled", "WriterTerminated") and r["peer_order"] == "PEER_NO_ACK":
        return "WS_OK_PEER_NO_ACK"
    return "GC_UNRESOLVED"


def verified_result(r):
    # Preserve R40.8 session_result. Closed requires independent peer, FIFO,
    # two-direction integrity and transport completion evidence.
    if not r["transfer_ok"] or r["rc"] != 0 or r["session_result"] == "DATA_AT_RISK":
        return r["session_result"]
    if not r["upload_ok"]:
        return "UPLOAD_UNVERIFIED"
    if r["gc"] == "Closed" and r["session_result"] == "GC_UNRESOLVED" and (
            r["peer_order"] == "PEER_NO_ACK" and r["api_outcome"] == "PeerObserved(Closed)"
            and r["START"] == 1 and not r["CLOSE_ENQUEUED"] and not r["ACK_RECEIVED"]
            and r["fifo_state"] == "NO_DATA_OBSERVED" and r["ws_rx"] == "BOTH"):
        return "PEER_CLOSED_BEFORE_ENQUEUE"
    return r["session_result"]


def classify(run, data):
    pause, deadline = CASES[run[0]]
    size = SIZES[run[0]]
    header = data.get("header", {})
    valid = all(header.get(k) == v for k, v in
                dict(SIZE=str(size), PAUSE=str(pause), MODE="client", REPS="1").items())
    client = data.get("client", [])
    c = fields(client[0]) if len(client) == 1 else {}
    sha = c.get("sha256", "")
    transfer = bool(valid and c.get("ok") == "True" and c.get("got") == c.get("size") == str(size)
                    and re.fullmatch("[0-9a-f]{64}", sha) and sha == c.get("expected_sha256"))
    events = [fields(s) for s in data.get("events", [])]
    sessions = [e for e in events if e.get("event") == "GC_SESSION"]
    sid = sessions[0].get("sid", "") if len(sessions) == 1 else ""
    group = [e for e in events if sid and e.get("sid") == sid]
    counts = Counter(e.get("event", "").removeprefix("GC_") for e in group)
    missing = [k for k in REQUIRED if counts[k] != 1]
    reason = next((e.get("reason", "RESULT_ERR") for e in group if e.get("event") == "GC_RESULT_ERR"), "")
    elapsed = next((e.get("elapsed_us", "") for e in group if e.get("event") in ("GC_RESULT_OK", "GC_RESULT_ERR")), "")
    if not valid or not sid or sessions[0].get("deadline_s") != str(deadline):
        result = "UNMEASURED"
    elif counts["RESULT_OK"] + counts["RESULT_ERR"] > 1:
        result = "UNMEASURED"
    elif counts["OUTBOUND_TIMEOUT"]:
        result = "OUTBOUND_TIMEOUT"
    elif reason:
        result = reason
    elif counts["PUMP_SOCKET_CLOSED"] or counts["PUMP_EMIT_CLOSED"]:
        result = "PUMP_CLOSED" if not counts["START"] else "UNMEASURED"
    # Local FIFO flush/ACK and transport status are independent axes.
    elif any(counts[k] for k in ("ACK_ERROR", "ACK_MISSING", "FLUSH_ERROR", "ACK_DEADLINE",
                                  "ALREADY_CLOSING", "STOP")):
        result = "EVENT_ERROR"
    elif missing or not elapsed.isdigit():
        result = "UNMEASURED"
    else:
        result = "OK"
    row = dict(**fifo_snapshot(group),
                omitted=counts["EIO_CLOSE_OMITTED"], peer_stop=counts["PEER_STOP"],
                tail_started=counts["TAIL_START"], tail_error=counts["TAIL_ERR"] + counts["TAIL_EOF"],
                tail_kind=next((e.get("kind", "") for e in group if e.get("event") == "GC_TAIL_ERR"), ""),
                run=run, pause=pause, deadline=deadline, sid=sid, sessions=len(sessions),
                rc=data.get("rc"), got=c.get("got"), sha=sha, expected=c.get("expected_sha256"),
                transfer_ok=transfer, gc=result, elapsed_us=elapsed, missing_or_duplicate=" ".join(missing),
                **server_close(group, result), **close_trace(data.get("front", []), sid, group),
                **lifecycle(group, result), **{k: counts[k] for k in REQUIRED})

    row["late_data"] = counts["TAIL_DATA"] + row["WS_LATE_DATA"]
    row["tail_timeout"] = counts["TAIL_TIMEOUT"]
    row["session_result"] = session_result(row)
    targets = data.get("target", [])
    target = targets[0] if len(targets) == 1 else {}
    row["upload_ok"] = bool(target.get("match") is True and target.get("bytes") == size
                            and c.get("sent_a_bytes") == str(size)
                            and re.fullmatch("[0-9a-f]{64}", c.get("sent_a_sha256", ""))
                            and target.get("sha256") == target.get("expected_sha256") == c["sent_a_sha256"])
    row["api_outcome"] = next((e.get("value", "") for e in group if e.get("event") == "GC_OUTCOME"), "")
    failures = [e for e in group if e.get("event") == "GC_X3_FAILURE"]
    row["failure_batch"] = ""
    if row["writer_error_kind"] == "SendAfterClosing":
        f = failures[0] if len(failures) == 1 else {}
        row["failure_batch"] = ("CLOSE_ONLY" if f.get("only_close") == "true"
            and f.get("packet") == "close" and f.get("data") == "0" and f.get("total") == "1"
            else "DATA_PRESENT" if f.get("data", "").isdigit() and int(f["data"]) > 0 else "UNKNOWN")
    row["failure_phase"] = failures[0].get("phase", "") if len(failures) == 1 else ""
    row["verified_result"] = verified_result(row)
    return row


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
        timeouts = [r for r in group if r["gc"] == "DrainTimeout"]
        def distribution(key):
            return dict(Counter(r[key] for r in group if r[key]))
        all_times = [int(r["elapsed_us"]) for r in group if r["elapsed_us"].isdigit()]
        waits = [r["reply_wait_us"] for r in group if r["reply_wait_us"] is not None]
        summary[case] = dict(session_result=distribution("session_result"),
                             upload_ok=sum(r["upload_ok"] for r in group),
                             verified_result=distribution("verified_result"),
                             api_outcome=distribution("api_outcome"),
                             failure_batch=distribution("failure_batch"),
                             failure_phase=distribution("failure_phase"),
                             fifo_state=distribution("fifo_state"), reply_error=distribution("reply_error"),
                             reply_io=distribution("reply_io"), reply_os=distribution("reply_os"),
                             tail_kind=distribution("tail_kind"),
                             tail_started=sum(r["tail_started"] for r in group),
                             tail_timeout=sum(r["tail_timeout"] for r in group),
                             late_data_sessions=sum(bool(r["late_data"]) for r in group),
                             omitted_sessions=sum(bool(r["omitted"]) for r in group),
                             peer_stop_sessions=sum(bool(r["peer_stop"]) for r in group),
                             session_by_gc=dict(Counter(
                                 f"{r['session_result']}/{r['gc']}/{r['ws_rx']}/{r['fifo_state']}"
                                 for r in group)),
                             reply_wait_samples=len(waits),
                             reply_wait_median_us=statistics.median(waits) if waits else None,
                             reply_wait_max_us=max(waits, default=None),
                             writer_revision=distribution("writer_revision"),
                             client_revision=distribution("client_revision"),
                             wd_revision=distribution("wd_revision"),
                             reply_wait=distribution("reply_wait"),
                             peer_order=distribution("peer_order"), peer_gc=distribution("peer_gc"),
                             server_flush=distribution("server_flush"),
                             server_close=distribution("server_close"),
                             server_close_timeout=sum(r["server_close_timeout"] for r in group),
                             peer_writer=dict(Counter(
                                 f"{r['peer_gc']}/{r['writer_error_kind'] or 'NO_ERR_EVENT'}" for r in group)),
                             handshake=dict(Counter(
                                 f"{r['ws_rx']}/{r['reply_wait']}/{r['server_flush']}/{r['server_close']}"
                                 for r in group)),
                             disconnect_armed=sum(r["disconnect_armed"] for r in group),
                             disconnect_result=distribution("disconnect_result"),
                             duplicate_disconnect=sum(r["disconnect_calls"] > 1 or r["DISCONNECT"] > 1 for r in group),
                             disconnect_by_transport=dict(Counter(
                                 f"{r['disconnect_result']}/{r['explicit_close']}/{r['ws_rx']}/{r['read_kind']}"
                                 for r in group)),
                             client_bound=sum(r["client_bound"] for r in group),
                             ws_rx=distribution("ws_rx"), explicit_close=distribution("explicit_close"),
                             server_ws_rx=sum(r["server_ws_rx"] for r in group),
                             client_sessions={k: sum(bool(r[k]) for r in group if r["client_bound"])
                                              for k in CLIENT_EVENTS},
                             close_by_result=dict(Counter(
                                 f"{r['gc']}/{r['read_kind']}/{r['explicit_close']}/{r['ws_rx']}"
                                 for r in group)),
                             read_kind=distribution("read_kind"),
                             io_kind=distribution("io_kind"), os_code=distribution("os_code"),
                             read_phase=distribution("read_phase"),
                             read_by_result=dict(Counter(f"{r['gc']}/{r['read_kind']}/{r['read_phase']}" for r in group)),
                             writer_error_kind=distribution("writer_error_kind"),
                             writer_cancelled=sum(r["writer_cancelled"] for r in group),
                             writer_errors=sum(r["writer_error"] for r in group),
                             stop_phase=distribution("stop_phase"),
                             gc_elapsed_samples=len(all_times),
                             gc_total_us=sum(all_times), gc_max_us=max(all_times, default=None),
                             gc_started=sum(r["START"] == 1 for r in group),
                             gc_ok_no_read_error=sum(r["gc"] == "OK" and r["read_kind"] == "NONE" for r in group),
                             planned=n, transfer_ok=sum(r["transfer_ok"] for r in group),
                             gc_ok=len(times), gc_pct=round(100 * len(times) / n, 2),
                             outcomes=dict(Counter(r["gc"] for r in group)),
                             timed_writer_sessions=sum(r["clock_valid"] and r["writer_started"] for r in group),
                             timeout_last_stage=dict(Counter(r["timeout_last_stage"] for r in timeouts)),
                             timeout_early_exit=dict(Counter(r["pre_deadline_exit"] for r in timeouts)),
                             timeout_sender_held=dict(Counter(r["sender_held"] for r in timeouts)),
                             early_exit_with_sender=sum(r["pre_deadline_exit"] != "NOT_OBSERVED"
                                                        and r["sender_held"] == "true" for r in timeouts),
                             pump_closed=sum(r["pump_closed"] for r in group),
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
            ap.error("Use --bin PATH, unique case letters A-I and positive --reps")
        binary = args.bin.resolve(strict=True)
        digest = hashlib.sha256(binary.read_bytes()).hexdigest()
        root.mkdir(parents=True, exist_ok=False)
        plan = dict(cases=args.run, reps=args.reps, binary_sha256=digest, mode="client",
                    revision="R40.9", reply_wait_ms=1000, sizes={k:SIZES[k] for k in args.run}, rcvbuf=8388608, matrix=CASES)
        manifest.write_text(json.dumps(plan, indent=2) + "\n")
        for i in range(1, args.reps + 1):
            for case in args.run:
                run = f"{case}{i:02}"
                print(run, flush=True)
                if hashlib.sha256(binary.read_bytes()).hexdigest() != digest:
                    raise SystemExit("Binary changed; stopped")
                data = trial(binary, *CASES[case], SIZES[case])
                (root / (run + ".json")).write_text(json.dumps(data, indent=2) + "\n")
                print(classify(run, data)["gc"], flush=True)
    saved = json.loads(manifest.read_text())
    if saved.get("revision") == "R40.9":
        if saved.get("sizes") != {k:SIZES[k] for k in saved["cases"]}:
            raise SystemExit("Case size mismatch")
    summarize(root, saved)
    if saved.get("revision") in ("R40.5", "R40.6", "R40.7", "R40.8", "R40.9"):
        report = json.loads((root / "summary.json").read_text())
        if saved["revision"] == "R40.9" and any(
                v[key] != {rev: v["planned"]} for v in report.values()
                for key,rev in (("writer_revision","R40.9"),("client_revision","R40.8"),("wd_revision","R40.9"))):
            raise SystemExit("R40.9 revision mismatch")
        if saved["revision"] in ("R40.7", "R40.8") and any(
                v[key] != {saved["revision"]: v["planned"]} for v in report.values()
                for key in ("client_revision", "wd_revision", "writer_revision")):
            raise SystemExit("WS revision mismatch: see results.csv")
        if saved["revision"] in ("R40.6", "R40.7", "R40.8", "R40.9") and any(
                v["disconnect_armed"] != v["planned"] for v in report.values()):
            raise SystemExit("WSTP disconnect probe missing: see results.csv")
        if any(v["client_bound"] != v["planned"] for v in report.values()):
            raise SystemExit("Missing or invalid client trace: see results.csv")
    if saved.get("revision") in ("R40.3", "R40.4", "R40.5", "R40.6", "R40.7", "R40.8", "R40.9"):
        for case in saved["cases"]:
            for i in range(1, saved["reps"] + 1):
                if not (root / f"{case}{i:02}.json").is_file():
                    raise SystemExit("Incomplete evidence: see results.csv")


if __name__ == "__main__":
    main()
