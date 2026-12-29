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
