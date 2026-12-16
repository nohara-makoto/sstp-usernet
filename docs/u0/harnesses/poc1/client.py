import socket
import sys

s = socket.socket()
s.bind(("10.10.10.9", 0))
s.settimeout(5)
s.connect(("10.10.10.1", 8080))
s.sendall(b"ping-poc1")
data = s.recv(1024)
print("CLIENT_ECHO", data)
assert data == b"ping-poc1", data
s.close()
print("CLIENT_OK")