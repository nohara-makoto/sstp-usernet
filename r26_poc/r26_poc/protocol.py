"""Minimal experimental credit-based stream protocol (R26 P4 PoC).

This is an isolated harness protocol. It is not the production WSTP/Engine.IO
wire and is not enabled by any product binary.

Framing: u32 big-endian payload length (excluding the type byte), one type
byte, then payload. Lengths are validated before allocation by the link.

Message types:
  SETTINGS 1: negotiation/settings (version, caps, windows, budgets, nonce)
  DATA     2: stream u64 + payload
  CREDIT   3: stream u64, dir u8, cumulative u64, nonce u64
  FIN      4: stream u64, dir u8
  RESET    5: stream u64, reason u32, message bytes

Direction numbering is connection-level: 0 = client->server, 1 = server->client.
The client sends DATA/CREDIT-direction-0 and the server sends direction 1.
A peer grants credits for the direction it receives, using cumulative counters
to avoid duplicate accounting.
"""

import struct

T_SETTINGS = 1
T_DATA = 2
T_CREDIT = 3
T_FIN = 4
T_RESET = 5

DIR_C2S = 0
DIR_S2C = 1

PROTOCOL_VERSION = 1
LEGACY_VERSION = 0

CAP_CREDIT = 1 << 0
CAP_FIN = 1 << 1
CAP_RESET = 1 << 2


class FrameTooLarge(Exception):
    def __init__(self, length):
        super().__init__(f"frame length {length} exceeds limit")
        self.length = length


def encode_message(mtype, payload):
    # Length excludes the type byte: frame = u32 length | u8 type | payload.
    return struct.pack(">I", len(payload)) + bytes([mtype]) + payload


def parse_frame(buf):
    """Return (mtype, payload, consumed) or None if incomplete.

    The caller must not allocate based on an untrusted length before checking
    it against the negotiated maximum. Length excludes the type byte.
    """
    if len(buf) < 5:
        return None
    length = struct.unpack(">I", buf[:4])[0]
    total = 5 + length
    if len(buf) < total:
        return None
    return buf[4], buf[5:total], total


def pack_settings(versions, caps, init_c2s, init_s2c, max_window, max_frame,
                  queue_elements, session_budget, global_budget, nonce):
    # version u8, caps u64, init_c2s u64, init_s2c u64, max_window u64,
    # max_frame u32, queue_elements u32, session_budget u64, global_budget u64,
    # nonce u64
    return struct.pack(
        ">BQQQQIIQQQ",
        versions,
        caps,
        init_c2s,
        init_s2c,
        max_window,
        max_frame,
        queue_elements,
        session_budget,
        global_budget,
        nonce,
    )


def unpack_settings(payload):
    if len(payload) != 65:
        raise ValueError("bad settings payload length")
    (versions, caps, init_c2s, init_s2c, max_window, max_frame,
     queue_elements, session_budget, global_budget, nonce) = struct.unpack(
        ">BQQQQIIQQQ", payload)
    return {
        "versions": versions,
        "caps": caps,
        "init_c2s": init_c2s,
        "init_s2c": init_s2c,
        "max_window": max_window,
        "max_frame": max_frame,
        "queue_elements": queue_elements,
        "session_budget": session_budget,
        "global_budget": global_budget,
        "nonce": nonce,
    }


def pack_data(stream, payload):
    return struct.pack(">Q", stream) + payload


def unpack_data(payload):
    if len(payload) < 8:
        raise ValueError("short data header")
    return struct.unpack(">Q", payload[:8])[0], payload[8:]


def pack_credit(stream, direction, cumulative, nonce):
    return struct.pack(">QBQQ", stream, direction, cumulative, nonce)


def unpack_credit(payload):
    if len(payload) != 25:
        raise ValueError("bad credit payload length")
    return struct.unpack(">QBQQ", payload)


def pack_fin(stream, direction):
    return struct.pack(">QBB", stream, direction, 0)


def unpack_fin(payload):
    if len(payload) != 10:
        raise ValueError("bad fin payload length")
    stream, direction, _flags = struct.unpack(">QBB", payload)
    return stream, direction


def pack_reset(stream, reason, message=b""):
    return struct.pack(">QII", stream, reason, len(message)) + message


def unpack_reset(payload):
    if len(payload) < 16:
        raise ValueError("short reset payload")
    stream, reason, mlen = struct.unpack(">QII", payload[:16])
    if len(payload) != 16 + mlen:
        raise ValueError("bad reset message length")
    msg = payload[16:16 + mlen]
    return stream, reason, msg