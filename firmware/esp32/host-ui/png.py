#!/usr/bin/env python3
"""Render host specimens as lossless RGB PNGs using only the standard library."""
import pathlib
import struct
import subprocess
import zlib

def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

for name, args in (("specimen.png", []), ("glyphs.png", ["glyphs"])):
    rgb = subprocess.run(["build/shots", *args], check=True, stdout=subprocess.PIPE).stdout
    if len(rgb) != 320 * 480 * 3:
        raise ValueError("unexpected image size")
    raw = b"".join(b"\0" + rgb[y*960:(y+1)*960] for y in range(480))
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    path = pathlib.Path("build") / name
    path.write_bytes(png)
    print(path)
