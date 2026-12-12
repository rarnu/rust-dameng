#!/usr/bin/env python3
"""Capture full wire frames (64-byte header + payload) for SELECT fixtures,
to be embedded as test fixtures in dameng-protocol wire conformance tests."""
import socket, struct

def frame(msg_type, handle, payload=b"", params=None):
    buf = bytearray(64)
    struct.pack_into("<i", buf, 0, handle)
    buf[4] = msg_type
    struct.pack_into("<i", buf, 6, len(payload))
    if params:
        for off, data in params.items():
            buf[off:off+len(data)] = data
    cs = 0
    for i in range(19):
        cs ^= buf[i]
    buf[19] = cs
    return bytes(buf) + payload

def exec5(sql, has_rs=True):
    """Replicates sync build_exec_frame_with_opts (570592b layout)."""
    opts = bytearray(44)
    opts[0] = 1                      # auto_commit
    opts[1] = 1                      # has_result_set
    opts[3] = 1                      # exec flag
    opts[7:15] = struct.pack("<q", (1 << 63) - 1)  # maxRows
    if has_rs:
        opts[18] = 1                 # rsEncoding byte @38
    body = sql.encode() + b"\x00"
    buf = bytearray(64 + len(body))
    struct.pack_into("<i", buf, 0, 0)
    buf[4] = 5                       # EXEC
    struct.pack_into("<i", buf, 6, len(body))
    buf[20:64] = opts
    cs = 0
    for i in range(19):
        cs ^= buf[i]
    buf[19] = cs
    buf[64:] = body
    return bytes(buf)

def read_frame(s):
    hdr = b""
    while len(hdr) < 64:
        c = s.recv(64 - len(hdr))
        if not c:
            raise RuntimeError("closed")
        hdr += c
    blen, = struct.unpack_from("<i", hdr, 6)
    payload = b""
    while len(payload) < blen:
        c = s.recv(min(65536, blen - len(payload)))
        if not c:
            break
        payload += c
    return hdr, payload

s = socket.create_connection(("127.0.0.1", 5236), timeout=10)
ver = b"7.6.0.0"
s.sendall(frame(200, 0, struct.pack("<i", len(ver)) + ver + b"\x00" + struct.pack("<i", 64) + bytes(range(64))))
read_frame(s)
lp = (struct.pack("<i", 6) + b"SYSDBA" + struct.pack("<i", 9) + b"SYSDBA001"
      + b"\x00\x00\x00\x00" + struct.pack("<i", 11) + b"unix darwin"
      + struct.pack("<i", 9) + b"127.0.0.1" + b"\x00")
s.sendall(frame(1, 0, lp, {24: struct.pack("<i", 1), 32: bytes([0])}))
read_frame(s)

def select(sql, tag):
    s.sendall(frame(3, 0)); read_frame(s)
    s.sendall(exec5(sql))
    hdr, payload = read_frame(s)
    print(f"--- {tag} HEADER: {hdr.hex()}")
    print(f"--- {tag} PAYLOAD: {payload.hex()}")

select("SELECT CAST('2024-06-15 10:30:00.123456' AS TIMESTAMP) AS TS FROM DUAL", "TIMESTAMP")
select("SELECT CAST(12.34 AS DECIMAL(10,2)) AS D FROM DUAL", "DECIMAL")
select("SELECT CAST(12345 AS DECIMAL(10,2)) AS D FROM DUAL", "DECIMAL_INT")
select("SELECT CAST('' AS VARCHAR(10)) AS E FROM DUAL", "EMPTY_STR")
select("INSERT INTO T_FX_CAPTURE VALUES (1)", "DML_INSERT")
s.close()
