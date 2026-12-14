#!/bin/sh
# Peer VTEP entrypoint (test rig only): inside this container's netns,
# create bridge + kernel VXLAN device toward the product container,
# address the LAN segment, then run the LAN echo server.
# Env: PEER_IP (this container's podman-network IP), PRODUCT_IP.
set -e
PEER_IP="${PEER_IP:?}"
PRODUCT_IP="${PRODUCT_IP:?}"
ip link add br0 type bridge
ip link set br0 up
ip link add vx0 type vxlan id 100 local "$PEER_IP" remote "$PRODUCT_IP" dstport 4789 dev eth0
ip link set vx0 address 02:00:00:00:00:02
ip link set vx0 up
ip link set vx0 master br0
ip link set br0 address 02:00:00:00:00:02
ip addr add 172.31.255.2/30 dev br0
ip addr add 10.20.0.5/32 dev br0
ip route add 10.100.0.0/24 via 172.31.255.1 dev br0
sysctl -w net.ipv4.conf.all.rp_filter=0 >/dev/null 2>&1 || true
ip link show br0 | grep -i ether || true
exec python3 -B /echo_lan.py 10.20.0.5
