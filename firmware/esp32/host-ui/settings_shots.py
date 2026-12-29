#!/usr/bin/env python3
"""Render settings specimens in a single sheet."""
import pathlib
import struct
import subprocess
import zlib


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


data = subprocess.run(["build/settings_shots"], check=True, stdout=subprocess.PIPE).stdout
size = 320 * 480 * 3
if len(data) != 20 * size:
    raise ValueError("unexpected settings image size")
rows = []
for y in range(960):
    row = y // 480
    line = y % 480
    rows.append(b"\0" + b"".join(data[(row * 2 + col) * size + line * 960:
                                      (row * 2 + col) * size + (line + 1) * 960]
                                  for col in range(2)))
png = (b"\x89PNG\r\n\x1a\n" +
       chunk(b"IHDR", struct.pack(">IIBBBBB", 640, 960, 8, 2, 0, 0, 0)) +
       chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
path = pathlib.Path("build/settings-sheet.png")
path.write_bytes(png)
print(path)

for i, state in enumerate(("unavailable", "off", "connecting", "login", "connected")):
    for theme in range(2):
        frame = data[(10 + i * 2 + theme) * size:(11 + i * 2 + theme) * size]
        lines = [b"\0" + frame[y * 960:(y + 1) * 960] for y in range(480)]
        png = (b"\x89PNG\r\n\x1a\n" +
               chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) +
               chunk(b"IDAT", zlib.compress(b"".join(lines), 9)) + chunk(b"IEND", b""))
        path = pathlib.Path("build/settings-" + state + ("-gentle.png" if theme else "-hood.png"))
        path.write_bytes(png)
        print(path)

rows = []
for y in range(1440):
    row = y // 480
    line = y % 480
    rows.append(b"\0" + b"".join(data[(4 + row * 2 + col) * size + line * 960:
                                      (4 + row * 2 + col) * size + (line + 1) * 960]
                                  for col in range(2)))
png = (b"\x89PNG\r\n\x1a\n" +
       chunk(b"IHDR", struct.pack(">IIBBBBB", 640, 1440, 8, 2, 0, 0, 0)) +
       chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
path = pathlib.Path("build/quiet-settings.png")
path.write_bytes(png)
print(path)
