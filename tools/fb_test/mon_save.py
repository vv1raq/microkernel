#!/usr/bin/env python3
"""Ask the running QEMU HMP monitor to save the synthetic framebuffer.

HMP parses bare arguments as expressions, so the absolute output path must be
quoted.
"""
import os
import socket
import time

path = "/tmp/qmon"
if not os.path.exists(path):
    raise SystemExit("no QEMU monitor socket")

s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(path)
s.settimeout(5)
time.sleep(0.2)
try:
    s.recv(4096)
except Exception:
    pass
s.sendall(b'pmemsave 0x50000000 0x100000 "/tmp/fb.raw"\n')
time.sleep(0.5)
try:
    s.recv(65536)
except Exception:
    pass
s.close()
print("pmemsave done:", os.path.exists("/tmp/fb.raw"))
