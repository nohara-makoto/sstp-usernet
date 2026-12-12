#!/usr/bin/env python3
"""Independent network client for the OCI rig (Phase D).

Runs inside a throwaway Alpine/python test container on a *named* network
and exercises the controlled echo server by container name. Prints one
PASS/FAIL line per check; exit code 0 iff all checks pass. Kept separate
from the product image: this never runs inside sstp-usernet containers.
"""
import socket
import sys
import threading

HOST = sys.argv[1] if len(sys.argv) > 1 else "echo"
failures = 0


def check(name, fn):
    global failures
    try:
        fn()
        print(f"PASS: {name}")
    except Exception as e:  # noqa: BLE001 - test client, report everything
        failures += 1
        print(f"FAIL: {name}: {e}")


def tcp_echo():
    with socket.create_connection((HOST, 9999), timeout=5) as s:
        s.sendall(b"hello-tcp")
        # Half-close: signal EOF on the write side, still read the echo.
        s.shutdown(socket.SHUT_WR)
        data = b""
        while True:
            chunk = s.recv(4096)
            if not chunk:
                break
            data += chunk
    assert data == b"hello-tcp", data


def tcp_refused():
    try:
        socket.create_connection((HOST, 65000), timeout=3)
    except (ConnectionRefusedError, TimeoutError, OSError):
        return
    raise AssertionError("connection to closed port unexpectedly succeeded")


def simultaneous():
    results = {}

    def worker(i):
        with socket.create_connection((HOST, 9999), timeout=5) as s:
            msg = f"sim-{i}".encode()
            s.sendall(msg)
            results[i] = s.recv(4096)

    threads = [threading.Thread(target=worker, args=(i,)) for i in range(5)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=10)
    for i in range(5):
        assert results.get(i) == f"sim-{i}".encode(), results


def udp_echo():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.settimeout(5)
    s.sendto(b"hello-udp", (HOST, 9999))
    data, _ = s.recvfrom(4096)
    assert data == b"hello-udp", data
    s.close()


def udp_no_response():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.settimeout(2)
    s.sendto(b"nobody-home", (HOST, 65001))
    try:
        s.recvfrom(4096)
        raise AssertionError("unexpected UDP reply from closed port")
    except (socket.timeout, TimeoutError):
        pass
    finally:
        s.close()


def http():
    with socket.create_connection((HOST, 8080), timeout=5) as s:
        s.sendall(b"GET / HTTP/1.0\r\nHost: echo\r\n\r\n")
        data = b""
        while True:
            chunk = s.recv(4096)
            if not chunk:
                break
            data += chunk
    assert b"sstp-oci-http-ok" in data, data[:120]


def dns():
    q = (
        b"\xab\xcd\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00"
        b"\x07example\x03com\x00\x00\x01\x00\x01"
    )
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.settimeout(5)
    s.sendto(q, (HOST, 5353))
    data, _ = s.recvfrom(512)
    s.close()
    assert data[2] & 0x80, "QR bit not set"
    assert int.from_bytes(data[6:8], "big") == 1, "answer count"
    assert data[-4:] == bytes([93, 184, 216, 34]), data[-4:]


for name, fn in [
    ("tcp-echo+half-close", tcp_echo),
    ("tcp-refused", tcp_refused),
    ("tcp-simultaneous-x5", simultaneous),
    ("udp-echo", udp_echo),
    ("udp-no-response-timeout", udp_no_response),
    ("http", http),
    ("dns-controlled", dns),
]:
    check(name, fn)

sys.exit(1 if failures else 0)
