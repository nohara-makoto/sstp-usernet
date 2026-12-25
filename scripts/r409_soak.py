"""Loopback-only sequential SOCKS5 echo through the persistent R39 front/server."""
import argparse
import asyncio
import hashlib
import json
import os
from pathlib import Path
import statistics
import time


def sample(pid):
    root = Path("/proc") / str(pid)
    rss = next(s for s in (root / "status").read_text().splitlines() if s.startswith("VmRSS:"))
    return dict(pid=pid, fd=len(list((root / "fd").iterdir())),
                threads=len(list((root / "task").iterdir())), rss_kib=int(rss.split()[1]))


def summarize(out):
    rows = [json.loads(line) for line in (out / "sessions.jsonl").read_text().splitlines()]
    report = dict(planned=1000, completed=len(rows), verified=sum(r["ok"] for r in rows),
                  unique_sids=len({r["sid"] for r in rows if r["sid"]}),
                  both=sum(r["both"] for r in rows), resources={})
    for side in ("front", "server"):
        samples = [r[side] for r in rows]
        d = report["resources"][side] = dict(pids=sorted({r["pid"] for r in samples}))
        for metric in ("fd", "threads", "rss_kib", "tokio"):
            vals = [r[metric] for r in samples if r[metric] is not None]
            if vals:
                d[metric] = dict(n=len(vals), first=vals[0], last=vals[-1], peak=max(vals),
                                 median_first100=statistics.median(vals[:100]),
                                 median_last100=statistics.median(vals[-100:]))
    (out / "summary.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    print(report)
    if (report["verified"] != 1000 or len(rows) != 1000 or report["unique_sids"] != 1000
            or any(len(d["pids"]) != 1 for d in report["resources"].values())):
        raise SystemExit("Incomplete soak, preserve evidence")


async def echo(reader, writer):
    try:
        data = await asyncio.wait_for(reader.readexactly(65536), 10)
        writer.write(data)
        await writer.drain()
    finally:
        writer.close()


async def exchange(port, target, payload):
    rd, wr = await asyncio.open_connection("127.0.0.1", port)
    try:
        wr.write(b"\x05\x01\x00")
        await wr.drain()
        if await rd.readexactly(2) != b"\x05\x00":
            raise ValueError("greeting")
        wr.write(b"\x05\x01\x00\x01\x7f\x00\x00\x01" + target.to_bytes(2, "big"))
        await wr.drain()
        header = await rd.readexactly(4)
        if header[:3] != b"\x05\x00\x00":
            raise ValueError("connect")
        n = (await rd.readexactly(1))[0] if header[3] == 3 else {1:4, 4:16}[header[3]]
        await rd.readexactly(n + 2)
        wr.write(payload)
        await wr.drain()
        return await rd.readexactly(len(payload))
    finally:
        wr.close()


def events(stream):
    while True:
        pos = stream.tell()
        line = stream.readline()
        if not line.endswith(b"\n"):
            stream.seek(pos)
            return
        if line.startswith((b"GC sid=", b"CC sid=", b"WD sid=")):
            yield dict(x.split("=", 1) for x in line.decode(errors="replace").split() if "=" in x)


async def run(out, front, server, port):
    out.mkdir(parents=True, exist_ok=False)
    binary = Path(os.environ["BIN"])
    (out/"plan.json").write_text(json.dumps(dict(count=1000, bytes=65536, front=front, server=server,
        binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest()), indent=2)+"\n")
    listener = await asyncio.start_server(echo, "127.0.0.1", 0)
    target = listener.sockets[0].getsockname()[1]
    with open("state/server.out","rb") as srv, open("state/front.out","rb") as cli, \
            (out/"sessions.jsonl").open("x") as log:
        for i in range(1,1001):
            srv.seek(0,2)
            cli.seek(0,2)
            start = time.monotonic()
            expected = hashlib.shake_256(str(i).encode()).digest(65536)
            got, error = b"", ""
            try:
                got = await asyncio.wait_for(exchange(port, target, expected), 20)
            except Exception as exc:
                error = type(exc).__name__
            entries = []
            end = time.monotonic()+5
            while True:
                entries.extend(events(srv))
                entries.extend(events(cli))
                sids = {e["sid"] for e in entries if e.get("event") == "GC_SESSION"}
                sid = next(iter(sids)) if len(sids)==1 else ""
                group = [e for e in entries if e.get("sid")==sid]
                names = {e.get("event") for e in group}
                if {"WS_LAST_DROP","GC_WRITER_DROP","GC_OUTCOME"} <= names or time.monotonic()>end:
                    break
                await asyncio.sleep(.01)
            def metrics(pid, event):
                rec = sample(pid)
                rec["tokio"] = next((int(e["tasks"]) for e in group if e.get("event")==event
                                     and e.get("tasks","").isdigit()), None)
                return rec
            row = dict(index=i, sid=sid, error=error, ok=got==expected, received=len(got),
                       sha256=hashlib.sha256(got).hexdigest(), expected=hashlib.sha256(expected).hexdigest(),
                       both="WS_CLOSE_RX" in names and any(e.get("event")=="GC_TRANSPORT_PEER_CLOSE"
                             and e.get("kind")=="ws" for e in group),
                       writer_drop="GC_WRITER_DROP" in names, client_drop="WS_LAST_DROP" in names,
                       front=metrics(front,"OK"), server=metrics(server,"GC_OUTCOME"),
                       seconds=round(time.monotonic()-start,6))
            print(json.dumps(row),file=log,flush=True)
            if i%50==0:
                print("R409_SOAK", i, flush=True)
            if not row["ok"]:
                break
    listener.close()
    await listener.wait_closed()

    # Idle sampling after all connections complete.
    idle_samples = []
    for delay in (0, 1, 5, 10, 30, 60, 120):
        if delay:
            await asyncio.sleep(delay)
        idle_sample = dict(delay=delay, front=sample(front), server=sample(server))
        # tokio task counts not available post-hoc; record None
        for side in ("front", "server"):
            idle_sample[side]["tokio"] = None
        idle_samples.append(idle_sample)
        print("IDLE_SAMPLE", delay, idle_sample["front"]["rss_kib"], idle_sample["server"]["rss_kib"], flush=True)
    (out / "idle-samples.json").write_text(json.dumps(idle_samples, indent=2) + "\n")


if __name__ == "__main__":
    ap=argparse.ArgumentParser()
    ap.add_argument("out",type=Path)
    ap.add_argument("--live",nargs=3,type=int,metavar=("FRONT_PID","SERVER_PID","PORT"))
    args=ap.parse_args()
    if args.live:
        asyncio.run(run(args.out,*args.live))
    summarize(args.out)
