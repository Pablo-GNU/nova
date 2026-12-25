#!/usr/bin/env python3
"""Render pairing and offline specimens in both themes."""
import pathlib
import struct
import subprocess
import zlib


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


size = 320 * 480 * 3
frames = []
for command, count in ((["build/pair_shots"], 9), (["build/pair_shots", "gentle"], 9),
                       (["build/idle_shots", "sheet"], 6)):
    data = subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout
    if len(data) != count * size:
        raise ValueError("unexpected image size")
    frames.extend(data[i * size:(i + 1) * size] for i in range(count))
rows = []
for y in range(6 * 480):
    row = y // 480
    line = y % 480
    rows.append(b"\0" + b"".join(frames[row * 4 + col][line * 960:(line + 1) * 960]
                                  for col in range(4)))
png = (b"\x89PNG\r\n\x1a\n" +
       chunk(b"IHDR", struct.pack(">IIBBBBB", 1280, 2880, 8, 2, 0, 0, 0)) +
       chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
path = pathlib.Path("build/pair-idle-comic-sheet.png")
path.write_bytes(png)
print(path)
