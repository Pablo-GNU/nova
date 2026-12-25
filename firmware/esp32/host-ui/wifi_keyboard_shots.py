#!/usr/bin/env python3
"""Render the seven keyboard states without changing the existing Wi-Fi specimens."""
import pathlib
import struct
import subprocess
import zlib


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


names = ("lower", "upper", "symbols", "more", "accent", "accent-upper", "caps-lock")
size = 320 * 480 * 3
data = subprocess.run(["build/wifi_shots", "keyboard"], check=True,
                      stdout=subprocess.PIPE).stdout
if len(data) != size * len(names):
    raise ValueError("unexpected keyboard image size")
for index, name in enumerate(names):
    frame = data[index * size:(index + 1) * size]
    raw = b"".join(b"\0" + frame[y * 960:(y + 1) * 960] for y in range(480))
    png = (b"\x89PNG\r\n\x1a\n" +
           chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) +
           chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))
    path = pathlib.Path("build") / ("wifi-keyboard-" + name + ".png")
    path.write_bytes(png)
    print(path)
