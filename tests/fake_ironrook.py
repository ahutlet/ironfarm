#!/usr/bin/env python3
"""A stand-in for `ironrook` in tests/farm.rs: `bench` prints a node count;
`datagen` writes games (well-formed, never the same twice) until its stop file
appears, trimming half a game at the end of its file first, as the real one does."""
import os
import sys
import time

if sys.argv[1] == "bench":
    print("12345 nodes 1000 nps")
    sys.exit()
opts = {}
for a in sys.argv[2:]:
    k, v = a.split("=", 1)
    opts[k] = v  # the last value counts
out = opts["out"]
open(out + ".args", "w").write(" ".join(f"{k}={v}" for k, v in opts.items()))
if os.path.exists(out):
    b = open(out, "rb").read()
    i = 0
    while i + 34 <= len(b) and i + 34 + 4 * int.from_bytes(b[i + 32:i + 34], "little") <= len(b):
        i += 34 + 4 * int.from_bytes(b[i + 32:i + 34], "little")
    os.truncate(out, i)
f = open(out, "ab", buffering=0)
began, n = time.time(), 0
while not os.path.exists(out + ".stop"):
    r = os.urandom(3)
    plies = 60 + r[0] % 60
    g = bytearray(34)
    g[:8] = (1 << 4 | 1 << (8 + r[1] % 40) | 1 << 60).to_bytes(8, "little")
    g[8], g[9], g[25], g[28] = 5, 13, r[2] % 50, r[2] % 3
    g[32:34] = plies.to_bytes(2, "little")
    moves = bytearray(os.urandom(4 * plies))
    moves[2:4] = (-32768).to_bytes(2, "little", signed=True)
    f.write(bytes(g + moves))
    n += plies
    if n % 5 == 0:
        print(f"  1.0 min  {n} positions  {n / (time.time() - began):.0f}/s  1 games", flush=True)
    time.sleep(0.01)
os.remove(out + ".stop")
