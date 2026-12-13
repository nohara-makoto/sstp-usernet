#!/usr/bin/env python3
"""Diagnostic probe for the real-VXLAN CI rig (not a test assertion):
hand-encapsulate one UDP packet toward 10.20.0.5:9999 and listen for the
kernel VTEP's encapsulated reply on the host underlay endpoint.
Env: SSTP_VXLAN_REAL_GW_MAC (bridge MAC), PROBE_SRC_IP/PORT/PEER defaults
match tests/vxlan_real.rs. Prints PROBE-OK or PROBE-FAIL; always exits 0
so the rig step can surface the diagnosis in the job log.
"""
import os
import socket
import struct
import sys


def csum(data):
    if len(data) % 2:
        data += b"\x00"
    s = sum(struct.unpack(f">{len(data)//2}H", data))
    s = (s >> 16) + (s & 0xFFFF)
    s += s >> 16
    return (~s) & 0xFFFF


def ip_bytes(src, dst):
    return socket.inet_aton(src), socket.inet_aton(dst)


def build_inner(src, dst, sport, dport, payload):
    sb, db = ip_bytes(src, dst)
    udp_len = 8 + len(payload)
    ip_len = 20 + udp_len
    ip_hdr = struct.pack(">BBHHHBBH", 0x45, 0, ip_len, 1, 0, 64, 17, 0) + sb + db
    ip_hdr = ip_hdr[:10] + struct.pack(">H", csum(ip_hdr)) + ip_hdr[12:]
    pseudo = sb + db + struct.pack(">BBH", 0, 17, udp_len)
    udp_hdr = struct.pack(">HHHH", sport, dport, udp_len, 0)
    ucs = csum(pseudo + udp_hdr + payload)
    udp_hdr = struct.pack(">HHHH", sport, dport, udp_len, ucs or 0xFFFF)
    return ip_hdr + udp_hdr + payload


def main():
    gw_mac = bytes(int(x, 16) for x in os.environ.get("SSTP_VXLAN_REAL_GW_MAC", "02:00:00:00:00:02").split(":"))
    local_mac = bytes([2, 0, 0, 0, 0, 1])
    inner = build_inner("10.100.0.100", "10.20.0.5", 47101, 9999, b"probe-ping")
    eth = gw_mac + local_mac + struct.pack(">H", 0x0800)
    vx = bytes([0x08, 0, 0, 0, 0, 0, 100, 0])
    frame = vx + eth + inner
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("10.99.0.1", 4789))
    s.settimeout(6)
    s.sendto(frame, ("10.99.0.2", 4789))
    print(f"PROBE-SENT len={len(frame)} gw_mac={gw_mac.hex()}", flush=True)
    try:
        data, addr = s.recvfrom(4096)
    except socket.timeout:
        print("PROBE-FAIL timeout waiting for encapsulated reply", flush=True)
        return
    print(f"PROBE-OK reply_from={addr} len={len(data)} head={data[:22].hex()}", flush=True)


if __name__ == "__main__":
    main()
