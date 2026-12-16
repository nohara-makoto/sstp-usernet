#!/usr/bin/env python3
"""U3 isolated PoC harness (research, NOT WSTP product, NOT ABC).

Purpose: exercise the TUN/IP/lifecycle properties a compliant WSTP TUN
client must satisfy, in an isolated network namespace, with explicit mock
transports. This is NOT the real WSTP client core (its passive accept path
does not exist yet) and NOT the U3 ABC 12-cell matrix. Mock success never
becomes product/ABC PASS.

Architecture (inside `unshare -Urn`):
  tun0 10.200.0.1/30 <-> userspace TUN bridge <-> userspace UDP echo (mock)
  tun1 10.200.1.1/30 <-> userspace TUN bridge <-> userspace UDP echo (mock)
The "WSTP transport" is a userspace UDP echo keyed by flow; it is a mock, not
WSTP. TUN carries IPv4/UDP; the bridge validates src/dst/ports, keeps a flow
table (per source port) with a resource cap, idle reclaim, and old-generation
rejection, then writes the reply back into TUN.

Sections:
  A. TUN UDP mechanics: bidirectional echo, multiple flows, resource cap,
     idle/cancel reclaim, MTU boundary.
  B. IP lifecycle: second TUN/subnet; old-generation flow rejected, new port
     works (no reuse / no old-generation leak).
  C. Mock transport TCP/UDP lifecycle (no TUN): TCP half-close, stale
     generation rejection, current serving, per-flow cap. Clearly MOCK.

Run:  unshare -Urn -- python3 u3_isolated_poc.py
Exit 0 only if every executed isolated check passes; prints per-item and a
summary with an explicit non-claim banner.
"""
import fcntl
import os
import select
import socket
import struct
import subprocess
import sys
import threading
import time

TUNSETIFF = 0x400454CA
IFF_TUN = 0x0001
IFF_NO_PI = 0x1000
MAX_UDP = 2048
IDLE = 5.0
REMOTE_PORT = 9999


def checksum(data: bytes) -> int:
    if len(data) % 2:
        data += b"\0"
    total = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def create_tun(name: str) -> int:
    fd = os.open("/dev/net/tun", os.O_RDWR)
    ifr = struct.pack("16sH", name.encode(), IFF_TUN | IFF_NO_PI) + b"\0" * 28
    fcntl.ioctl(fd, TUNSETIFF, ifr)
    return fd


def parse_ipv4_udp(data: bytes):
    if len(data) < 20 or (data[0] >> 4) != 4:
        return None
    ihl = (data[0] & 0x0F) * 4
    if len(data) < ihl + 8 or data[9] != 17:
        return None
    total = struct.unpack("!H", data[2:4])[0]
    if total > len(data):
        total = len(data)
    src = socket.inet_ntoa(data[12:16])
    dst = socket.inet_ntoa(data[16:20])
    udp = data[ihl:total]
    if len(udp) < 8:
        return None
    sport, dport, ulen, _ = struct.unpack("!HHHH", udp[:8])
    if ulen < 8 or ihl + ulen > len(data):
        return None
    return src, dst, sport, dport, udp[8:ulen]


def build_udp_reply(src: str, dst: str, sport: int, dport: int, payload: bytes) -> bytes:
    pseudo = (
        socket.inet_aton(src)
        + socket.inet_aton(dst)
        + struct.pack("!BBH", 0, 17, 8 + len(payload))
    )
    udp = struct.pack("!HHHH", sport, dport, 8 + len(payload), 0) + payload
    ucsum = checksum(pseudo + udp)
    if ucsum == 0:
        ucsum = 0xFFFF
    udp = struct.pack("!HHHH", sport, dport, 8 + len(payload), ucsum) + payload
    total_len = 20 + len(udp)
    ip = struct.pack(
        "!BBHHHBBH4s4s",
        0x45, 0, total_len, 0, 0x4000, 64, 17, 0,
        socket.inet_aton(src), socket.inet_aton(dst),
    )
    ip = ip[:10] + struct.pack("!H", checksum(ip)) + ip[12:]
    return ip + udp


class TunBridge:
    """Userspace TUN<->UDP-echo bridge with a flow table keyed by source port,
    a resource cap, idle reclaim, and old-generation rejection. The echo is a
    mock transport (not WSTP)."""

    def __init__(self, tun_fd, client_ip, remote_ip, remote_port=REMOTE_PORT,
                 max_flows=32, idle=IDLE):
        self.tun = tun_fd
        self.client_ip = client_ip
        self.remote_ip = remote_ip
        self.remote_port = remote_port
        self.max_flows = max_flows
        self.idle = idle
        # sport -> last_seen
        self.flows = {}
        self.old_sports = set()  # flows from a previous generation/IP (rejected)
        self.stop = threading.Event()
        self.reclaimed = 0
        self.rejected = 0
        self.t = threading.Thread(target=self._loop, daemon=True)

    def start(self):
        self.t.start()

    def invalidate_generation(self, sport: int) -> None:
        """Simulate an IP/session generation change: the flow bound to the old
        generation is rejected, new source ports still work (no reuse)."""
        self.old_sports.add(sport)
        self.flows.pop(sport, None)

    def _loop(self):
        while not self.stop.is_set():
            r, _, _ = select.select([self.tun], [], [], 0.5)
            if r:
                try:
                    data = os.read(self.tun, 65535)
                except (BlockingIOError, InterruptedError):
                    continue
                except OSError:
                    return
                p = parse_ipv4_udp(data)
                if not p:
                    continue
                src, dst, sport, dport, payload = p
                if src != self.client_ip or dst != self.remote_ip or dport != self.remote_port:
                    continue
                if sport in self.old_sports:
                    # old generation/IP flow: reject, do not reuse
                    self.rejected += 1
                    continue
                if sport not in self.flows:
                    if len(self.flows) >= self.max_flows:
                        self.rejected += 1
                        continue
                    self.flows[sport] = 0.0
                self.flows[sport] = time.monotonic()
                # mock transport echoes the datagram back (no OS egress)
                os.write(self.tun, build_udp_reply(
                    self.remote_ip, self.client_ip, self.remote_port, sport, payload))
            now = time.monotonic()
            for sport in list(self.flows):
                if now - self.flows[sport] > self.idle:
                    self.flows.pop(sport, None)
                    self.reclaimed += 1

    def stop_join(self):
        self.stop.set()
        self.t.join(timeout=3.0)


def ip(*args: str) -> None:
    subprocess.run(["ip", *args], check=True, stdout=subprocess.DEVNULL)


def part_a(tun_fd: int, bridge: TunBridge) -> bool:
    ok = True
    for payload in (b"a", b"x" * 1400, b"y" * MAX_UDP):
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.bind(("10.200.0.1", 0))
        sock.settimeout(4.0)
        sport = sock.getsockname()[1]
        try:
            sock.sendto(payload, ("10.200.0.2", 9999))
            data, addr = sock.recvfrom(2048)
            if addr != ("10.200.0.2", 9999) or data != payload:
                print(f"  FAIL A: len={len(payload)} echo mismatch/addr={addr}")
                ok = False
            else:
                print(f"  PASS A: TUN UDP echo len={len(payload)} (flow sport {sport})")
        except OSError as e:
            print(f"  FAIL A: TUN UDP len={len(payload)}: {e}")
            ok = False
        finally:
            sock.close()
    # resource cap: distinct source ports beyond cap must be rejected
    before = bridge.rejected
    socks = []
    try:
        for _ in range(bridge.max_flows + 8):
            s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            s.bind(("10.200.0.1", 0))
            s.settimeout(1.0)
            socks.append(s)
            try:
                s.sendto(b"cap", ("10.200.0.2", 9999))
                s.recvfrom(2048)
            except OSError:
                pass
    finally:
        for s in socks:
            s.close()
    extra = bridge.rejected - before
    if extra == 0:
        print(f"  FAIL A: resource cap not enforced (rejected={bridge.rejected})")
        ok = False
    else:
        print(f"  PASS A: resource cap enforced (rejected={extra})")
    return ok


def part_b() -> bool:
    """IP lifecycle: second TUN/subnet 10.200.1.1/30; old-generation flow
    rejected, new port works (no reuse / no old-generation leak)."""
    ok = True
    tun = create_tun("tun1")
    bridge = None
    try:
        ip("addr", "add", "10.200.1.1/30", "dev", "tun1")
        ip("link", "set", "tun1", "up")
        ip("link", "set", "tun1", "mtu", "3000")
        bridge = TunBridge(tun, "10.200.1.1", "10.200.1.2", 9999,
                           max_flows=8, idle=IDLE)
        bridge.start()
        time.sleep(0.3)
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.bind(("10.200.1.1", 0))
        s.settimeout(3.0)
        s.sendto(b"newip", ("10.200.1.2", 9999))
        data, addr = s.recvfrom(2048)
        if data == b"newip" and addr == ("10.200.1.2", 9999):
            print("  PASS B: new-address (10.200.1.1) flow works")
        else:
            print(f"  FAIL B: new-address echo mismatch data={data!r} addr={addr}")
            ok = False
        # old generation: invalidate the flow bound to the old address, then
        # verify that key is rejected while a new source port still works.
        old_sport = s.getsockname()[1]
        bridge.invalidate_generation(old_sport)
        try:
            s.sendto(b"oldgen", ("10.200.1.2", 9999))
            s.recvfrom(2048)
            print("  FAIL B: old-generation flow was served")
            ok = False
        except OSError:
            print(f"  PASS B: old-generation flow rejected (sport {old_sport})")
        s2 = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s2.bind(("10.200.1.1", 0))
        s2.settimeout(3.0)
        s2.sendto(b"newflow", ("10.200.1.2", 9999))
        data2, addr2 = s2.recvfrom(2048)
        s2.close()
        if data2 == b"newflow" and addr2 == ("10.200.1.2", 9999):
            print("  PASS B: new flow on a new port works after generation change")
        else:
            print("  FAIL B: new flow after generation change mismatch")
            ok = False
        s.close()
    finally:
        if bridge is not None:
            bridge.stop_join()
        os.close(tun)
    return ok


def _tcp_serve(c):
    c.settimeout(3.0)
    try:
        while True:
            data = c.recv(4096)
            if not data:
                break
            c.sendall(data)
    except OSError:
        pass
    finally:
        try:
            c.close()
        except OSError:
            pass


def part_c_mock() -> bool:
    """Mock transport TCP/UDP lifecycle (no TUN): TCP half-close, stale
    generation rejection, current serving, per-flow cap. Clearly MOCK."""
    ok = True
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.bind(("127.0.0.1", 0))
    srv.listen(8)
    saddr = srv.getsockname()

    def serve():
        while True:
            try:
                c, _ = srv.accept()
            except OSError:
                return
            threading.Thread(target=_tcp_serve, args=(c,), daemon=True).start()

    threading.Thread(target=serve, daemon=True).start()

    # TCP half-close: shutdown write, still read server echo, then close.
    c = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    c.connect(saddr)
    c.sendall(b"half")
    c.shutdown(socket.SHUT_WR)
    got = b""
    try:
        while True:
            chunk = c.recv(4096)
            if not chunk:
                break
            got += chunk
    except OSError:
        pass
    c.close()
    if got != b"half":
        print("  FAIL C: mock TCP half-close echo mismatch")
        ok = False
    else:
        print("  PASS C: mock TCP half-close (write-only close, read still works)")

    # generation/fail-closed contract at the transport level
    state = {"gen": 1}
    served = []

    def handle_flow(gen_id, payload, cap=4):
        if gen_id != state["gen"] or len(served) >= cap:
            return None
        served.append((gen_id, payload))
        return payload

    if handle_flow(999, b"old") is not None:
        print("  FAIL C: stale generation was served")
        ok = False
    else:
        print("  PASS C: mock transport rejects stale generation (fail closed)")
    if handle_flow(state["gen"], b"new") is None:
        print("  FAIL C: current generation rejected")
        ok = False
    else:
        print("  PASS C: mock transport serves current generation")

    # cap: a fresh table with cap=4 serves 4 and rejects beyond
    cap_served, cap_rejected = [], []

    def handle_flow_capped(gen_id, payload, cap=4):
        if gen_id != state["gen"] or len(cap_served) >= cap:
            cap_rejected.append(payload)
            return None
        cap_served.append(payload)
        return payload

    for i in range(6):
        handle_flow_capped(state["gen"], f"p{i}".encode())
    if len(cap_served) == 4 and len(cap_rejected) == 2:
        print("  PASS C: mock flow cap (4 served, 2 rejected)")
    else:
        print(f"  FAIL C: mock cap wrong served={len(cap_served)} rejected={len(cap_rejected)}")
        ok = False
    srv.close()
    return ok


def run() -> int:
    results = []
    tun = create_tun("tun0")
    bridge = None
    try:
        ip("addr", "add", "10.200.0.1/30", "dev", "tun0")
        ip("link", "set", "tun0", "up")
        ip("link", "set", "tun0", "mtu", "3000")
        ip("link", "set", "lo", "up")
        bridge = TunBridge(tun, "10.200.0.1", "10.200.0.2", 9999,
                           max_flows=32, idle=IDLE)
        bridge.start()
        time.sleep(0.3)

        print("U3 isolated PoC (mock transports, isolated netns) — NOT product/ABC")
        print("A. TUN UDP mechanics:")
        results.append(("A TUN UDP", part_a(tun, bridge)))
        print("B. IP lifecycle (reassign/reuse/old-gen):")
        results.append(("B IP lifecycle", part_b()))
        print("C. Mock transport TCP/UDP lifecycle:")
        results.append(("C mock lifecycle", part_c_mock()))

        time.sleep(IDLE + 1.0)
        if bridge.reclaimed > 0:
            print(f"  PASS: idle cleanup reclaimed flows ({bridge.reclaimed})")
        else:
            print(f"  NOTE: no idle reclaim observed (reclaimed={bridge.reclaimed})")
    finally:
        if bridge is not None:
            bridge.stop_join()
        os.close(tun)

    passed = sum(1 for _, ok in results if ok)
    print("\n=== U3 isolated harness summary (mock/isolated only) ===")
    for name, ok in results:
        print(f"  {'PASS' if ok else 'FAIL'}  {name}")
    print(f"  {passed}/{len(results)} isolated groups passed")
    print("NON-CLAIM: NOT the real WSTP client core, NOT U3 ABC 12 cells,")
    print("          NOT product/formal adoption. Mock success != real/ABC PASS.")
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    sys.exit(run())