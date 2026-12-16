#!/usr/bin/env python3
"""Minimal TUN mechanics smoke test in an isolated network namespace.

This validates that TUN read/write plus isolated-netns routing works here:
  tun0 10.200.0.1/30 <-> userspace bridge <-> 10.200.0.2 (remote endpoint)
A single UDP request/response is exchanged. It is NOT the WSTP/U3 product
path and must not be reported as U3 PASS; it is a harness/feasibility check.

Run inside the isolated netns, e.g.:
  unshare -Urn -- python3 u3_tun_smoke.py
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
CLIENT_IP = "10.200.0.1"
REMOTE_IP = "10.200.0.2"
REMOTE_PORT = 9999
MAGIC = b"u3-tun-smoke"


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
        0x45,
        0,
        total_len,
        0,
        0x4000,
        64,
        17,
        0,
        socket.inet_aton(src),
        socket.inet_aton(dst),
    )
    ip = ip[:10] + struct.pack("!H", checksum(ip)) + ip[12:]
    return ip + udp


def bridge(tun_fd: int, stop: threading.Event) -> None:
    while not stop.is_set():
        readable, _, _ = select.select([tun_fd], [], [], 0.5)
        if not readable:
            continue
        try:
            data = os.read(tun_fd, 65535)
        except (BlockingIOError, InterruptedError):
            continue
        except OSError:
            return
        parsed = parse_ipv4_udp(data)
        if not parsed:
            continue
        src, dst, sport, _dport, payload = parsed
        if src != CLIENT_IP or dst != REMOTE_IP or payload != MAGIC:
            continue
        reply = build_udp_reply(REMOTE_IP, CLIENT_IP, REMOTE_PORT, sport, payload)
        os.write(tun_fd, reply)
        stop.set()


def run() -> int:
    def ip(*args: str) -> None:
        subprocess.run(["ip", *args], check=True, stdout=subprocess.DEVNULL)

    tun = create_tun("tun0")
    try:
        ip("addr", "add", f"{CLIENT_IP}/30", "dev", "tun0")
        ip("link", "set", "tun0", "up")
        stop = threading.Event()
        t = threading.Thread(target=bridge, args=(tun, stop), daemon=True)
        t.start()

        client = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        client.bind((CLIENT_IP, 0))
        client.settimeout(3.0)
        client.sendto(MAGIC, (REMOTE_IP, REMOTE_PORT))
        data, addr = client.recvfrom(2048)
        client.close()
        t.join(timeout=2.0)
        if data != MAGIC or addr != (REMOTE_IP, REMOTE_PORT):
            print(f"FAIL: data={data!r} addr={addr}", file=sys.stderr)
            return 1
        print("PASS: TUN read/write + isolated-netns UDP round-trip")
        return 0
    finally:
        stop.set()
        os.close(tun)


if __name__ == "__main__":
    sys.exit(run())