#!/usr/bin/env python3
"""Render Wi-Fi states, keyboard pages and Gentleman examples."""
import pathlib
import struct
import subprocess
import zlib


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


size = 320 * 480 * 3
frames = []
for args, count in (([], 14), (["keyboard"], 7), (["gentle"], 3)):
    data = subprocess.run(["build/wifi_shots", *args], check=True,
                          stdout=subprocess.PIPE).stdout
    if len(data) != count * size:
        raise ValueError("unexpected Wi-Fi image size")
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
path = pathlib.Path("build/wifi-comic-sheet.png")
path.write_bytes(png)
print(path)

for theme in ("hood", "gentle"):
    data = subprocess.run(["build/wifi_shots", f"saved-{theme}"], check=True,
                          stdout=subprocess.PIPE).stdout
    if len(data) != 6 * size:
        raise ValueError("unexpected saved Wi-Fi image size")
    for i, label in enumerate(("list", "long", "pressed", "confirm", "failure", "automatic")):
        frame = data[i * size:(i + 1) * size]
        rows = [b"\0" + frame[y * 960:(y + 1) * 960] for y in range(480)]
        png = (b"\x89PNG\r\n\x1a\n" +
               chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) +
               chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
        path = pathlib.Path(f"build/wifi-saved-{theme}-{label}.png")
        path.write_bytes(png)
        print(path.resolve())
