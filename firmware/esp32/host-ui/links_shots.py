#!/usr/bin/env python3
"""Write each links screen specimen as an 8-bit RGB PNG."""
import pathlib
import struct
import subprocess
import zlib


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


names = ("home-unlinked", "home-unavailable", "home-off", "home-connecting", "home-login",
         "home-connected", "qr-preparing", "qr-ready", "qr-connected", "confirm-nova",
         "confirm-tailscale", "confirm-all", "busy", "failed-nova", "failed-tailscale",
         "failed-all", "done-nova", "done-tailscale", "done-all")
data = subprocess.run(["build/links_shots"], check=True, stdout=subprocess.PIPE).stdout
size = 320 * 480 * 3
if len(data) != len(names) * 2 * size:
    raise ValueError("unexpected links image size")
for i, name in enumerate(names):
    for theme in range(2):
        frame = data[(i * 2 + theme) * size:(i * 2 + theme + 1) * size]
        rows = [b"\0" + frame[y * 960:(y + 1) * 960] for y in range(480)]
        png = (b"\x89PNG\r\n\x1a\n" +
               chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) +
               chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
        path = pathlib.Path("build/links-" + name + ("-gentle.png" if theme else "-hood.png"))
        path.write_bytes(png)
        print(path)

# Contact sheets make it possible to review all variants together.
for theme in range(2):
    width, height = 320 * 5, 480 * 4
    rows = []
    for y in range(height):
        group, line = divmod(y, 480)
        parts = []
        for col in range(5):
            i = group * 5 + col
            if i < len(names):
                start = (i * 2 + theme) * size + line * 960
                parts.append(data[start:start + 960])
            else:
                parts.append(bytes([255]) * 960)
        rows.append(b"\0" + b"".join(parts))
    png = (b"\x89PNG\r\n\x1a\n" +
           chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) +
           chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
    path = pathlib.Path("build/links-sheet-" + ("gentle" if theme else "hood") + ".png")
    path.write_bytes(png)
    print(path)
