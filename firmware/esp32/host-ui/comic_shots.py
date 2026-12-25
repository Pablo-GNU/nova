#!/usr/bin/env python3
"""Write comic specimens from the portable renderer."""

import pathlib
import struct
import subprocess
import zlib


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


def main():
    data = subprocess.run(["build/comic_shots"], check=True, stdout=subprocess.PIPE).stdout
    frame_size = 320 * 480 * 3
    if len(data) != 2 * frame_size:
        raise ValueError("unexpected comic image size")
    for i, name in enumerate(("comic-idle.png", "comic-gentle-talk.png")):
        frame = data[i * frame_size:(i + 1) * frame_size]
        raw = b"".join(b"\0" + frame[y * 960:(y + 1) * 960] for y in range(480))
        png = (b"\x89PNG\r\n\x1a\n" +
               chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) +
               chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))
        path = pathlib.Path("build") / name
        path.write_bytes(png)
        print(path)


if __name__ == "__main__":
    main()
