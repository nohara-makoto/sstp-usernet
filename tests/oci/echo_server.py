#!/usr/bin/env python3
"""Controlled test echo server for the OCI test rig (tests/oci).

Serves, in a single process:
- TCP echo  on 9999 (thread per connection, half-close safe)
- UDP echo  on 9999
- DNS       on 5353/udp (fixed A answer 93.184.216.34, mirrors CI rig)
- HTTP      on 8080 (fixed body "sstp-oci-http-ok\n")

Test-only: never part of the product image. No logging of payloads.
"""
import socket
import threading


def tcp_echo():
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("0.0.0.0", 9999))
    srv.listen(16)
    while True:
        conn, _ = srv.accept()

        def handle(c=conn):
            c.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            try:
                while True:
                    data = c.recv(65536)
                    if not data:
                        break
                    c.sendall(data)
            except OSError:
                pass
            finally:
                c.close()

        threading.Thread(target=handle, daemon=True).start()


def udp_echo():
    srv = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    srv.bind(("0.0.0.0", 9999))
    while True:
        data, addr = srv.recvfrom(65536)
        srv.sendto(data, addr)


def dns():
    srv = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    srv.bind(("0.0.0.0", 5353))
    while True:
        data, addr = srv.recvfrom(512)
        if len(data) < 12:
            continue
        tid = data[:2]
        question = data[12:]
        resp = (
            tid
            + b"\x81\x80\x00\x01\x00\x01\x00\x00\x00\x00"
            + question
            + b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x3c\x00\x04"
            + bytes([93, 184, 216, 34])
        )
        srv.sendto(resp, addr)


def http():
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("0.0.0.0", 8080))
    srv.listen(16)
    body = b"sstp-oci-http-ok\n"
    while True:
        conn, _ = srv.accept()
        try:
            conn.recv(65536)
            conn.sendall(
                b"HTTP/1.1 200 OK\r\nContent-Length: "
                + str(len(body)).encode()
                + b"\r\nConnection: close\r\n\r\n"
                + body
            )
        except OSError:
            pass
        finally:
            conn.close()


for fn in (tcp_echo, udp_echo, dns, http):
    threading.Thread(target=fn, daemon=True).start()
threading.Event().wait()
