#!/usr/bin/env python3
"""Write 320x480 comic state sheets from the portable renderer."""

import pathlib
import struct
import subprocess
import zlib


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


def main():
    data = subprocess.run(["build/comic_shots"], check=True, stdout=subprocess.PIPE).stdout
    frame_size = 320 * 480 * 3
    if len(data) != 53 * frame_size:
        raise ValueError("unexpected comic image size")
    for i, label in enumerate(("sound", "silent")):
        frame = data[(51 + i) * frame_size:(52 + i) * frame_size]
        rows = [b"\0" + frame[y * 960:(y + 1) * 960] for y in range(480)]
        png = (b"\x89PNG\r\n\x1a\n" +
               chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) +
               chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
        path = pathlib.Path("build/idle-" + label + ".png")
        path.write_bytes(png)
        print(path)
    width = 1280
    height = 2880
    rows = []
    for row in range(height):
        group = row // 1440
        state_row = (row % 1440) // 480
        pixel_row = row % 480
        pixels = bytearray()
        for col in range(4):
            state = state_row * 4 + col
            if state >= 11:
                pixels.extend(bytes(320 * 3))
            else:
                offset = (group * 11 + state) * frame_size + pixel_row * 960
                pixels.extend(data[offset:offset + 960])
        rows.append(b"\0" + pixels)
    png = (b"\x89PNG\r\n\x1a\n" +
           chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) +
           chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
    path = pathlib.Path("build/comic-states.png")
    path.write_bytes(png)
    print(path)
    width = 960
    height = 1920
    rows = []
    for row in range(height):
        frame_row = row // 480
        pixel_row = row % 480
        pixels = bytearray()
        for col in range(3):
            index = 22 + frame_row * 3 + col
            offset = index * frame_size + pixel_row * 960
            pixels.extend(data[offset:offset + 960])
        rows.append(b"\0" + pixels)
    png = (b"\x89PNG\r\n\x1a\n" +
           chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) +
           chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
    path = pathlib.Path("build/comic-frames.png")
    path.write_bytes(png)
    print(path)
    width = 1920
    height = 480
    rows = []
    for row in range(height):
        pixels = bytearray()
        for col in range(6):
            offset = (34 + col) * frame_size + row * 960
            pixels.extend(data[offset:offset + 960])
        rows.append(b"\0" + pixels)
    png = (b"\x89PNG\r\n\x1a\n" +
           chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) +
           chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
    path = pathlib.Path("build/speaking-fixed.png")
    path.write_bytes(png)
    print(path)
    width = 1600
    height = 480
    rows = []
    for row in range(height):
        pixels = bytearray()
        for col in range(5):
            offset = (40 + col) * frame_size + row * 960
            pixels.extend(data[offset:offset + 960])
        rows.append(b"\0" + pixels)
    png = (b"\x89PNG\r\n\x1a\n" +
           chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) +
           chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
    path = pathlib.Path("build/scroll-sheet.png")
    path.write_bytes(png)
    print(path)
    rows = []
    for row in range(480):
        rows.append(b"\0" + data[10 * frame_size + row * 960:
                                  10 * frame_size + (row + 1) * 960])
    png = (b"\x89PNG\r\n\x1a\n" +
           chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) +
           chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
    path = pathlib.Path("build/night-sheet.png")
    path.write_bytes(png)
    print(path)
    for i, label in enumerate(("hood-short", "hood-long", "gentle-short", "gentle-long")):
        frame = data[(45 + i) * frame_size:(46 + i) * frame_size]
        rows = [b"\0" + frame[y * 960:(y + 1) * 960] for y in range(480)]
        png = (b"\x89PNG\r\n\x1a\n" +
               chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) +
               chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
        path = pathlib.Path("build/idle-" + label + ".png")
        path.write_bytes(png)
        print(path)
    for i, label in enumerate(("hood", "gentle")):
        frame = data[(49 + i) * frame_size:(50 + i) * frame_size]
        rows = [b"\0" + frame[y * 960:(y + 1) * 960] for y in range(480)]
        png = (b"\x89PNG\r\n\x1a\n" +
               chunk(b"IHDR", struct.pack(">IIBBBBB", 320, 480, 8, 2, 0, 0, 0)) +
               chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
        path = pathlib.Path("build/idle-away-" + label + ".png")
        path.write_bytes(png)
        print(path)
    # Speaking frames are grouped as hood thinking/speaking, then gentleman.
    # Crop the face at display coordinates [100, 220) x [225, 345).
    width = 3 * 120 * 3
    height = 2 * 120 * 3
    rows = []
    for row in range(height):
        group = row // 360
        source_row = 225 + (row % 360) // 3
        pixels = bytearray()
        for col in range(3):
            index = 25 + group * 6 + col
            offset = index * frame_size + source_row * 960 + 100 * 3
            source = data[offset:offset + 120 * 3]
            for x in range(120):
                pixels.extend(source[x * 3:x * 3 + 3] * 3)
        rows.append(b"\0" + pixels)
    png = (b"\x89PNG\r\n\x1a\n" +
           chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) +
           chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))
    path = pathlib.Path("build/mouth-sheet.png")
    path.write_bytes(png)
    print(path)


if __name__ == "__main__":
    main()
