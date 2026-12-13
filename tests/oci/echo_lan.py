#!/usr/bin/env python3
"""LAN-side echo server for the real-VXLAN CI rig: binds TCP+UDP echo on
one specific LAN IP (argv[1]) so reply source selection picks that IP
(not the underlay address). Test-only helper.
"""
import socket
import sys
import threading

ip = sys.argv[1]
port = 9999


def udp_echo():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind((ip, port))
    while True:
        d, a = s.recvfrom(65536)
        s.sendto(d, a)


def tcp_echo():
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind((ip, port))
    srv.listen(16)
    while True:
        c, _ = srv.accept()

        def handle(conn=c):
            try:
                while True:
                    d = conn.recv(65536)
                    if not d:
                        break
                    conn.sendall(d)
            except OSError:
                pass
            finally:
                conn.close()

        threading.Thread(target=handle, daemon=True).start()


threading.Thread(target=udp_echo, daemon=True).start()
tcp_echo()
