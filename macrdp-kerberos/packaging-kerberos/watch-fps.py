#!/usr/bin/env python3
"""Print the live telemetry of a server started with --stats-endpoint, once a second (default 20 s)."""
import os, socket, sys, time
path = os.path.expanduser("~/Library/Application Support/macrdp/stats.sock")
for _ in range(int(sys.argv[1]) if len(sys.argv) > 1 else 20):
    s = socket.socket(socket.AF_UNIX); s.settimeout(2); s.connect(path)
    data = b""
    while chunk := s.recv(4096): data += chunk
    print(data.decode().strip(), flush=True); time.sleep(1)
