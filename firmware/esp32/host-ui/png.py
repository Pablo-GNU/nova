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

wifi_names = ("searching", "list", "list-scrolled", "empty", "name", "password-hidden",
              "password-shown", "password-short", "connecting", "connected",
              "error-password", "error-not-found", "error-address", "error-timeout")
data = subprocess.run(["build/wifi_shots"], check=True, stdout=subprocess.PIPE).stdout
frame_size = 320 * 480 * 3
if len(data) != frame_size * len(wifi_names):
    raise ValueError("unexpected wifi image size")
frames = [data[i * frame_size:(i + 1) * frame_size] for i in range(len(wifi_names))]

def write_png(path, width, height, rows):
    raw = b"".join(b"\0" + row for row in rows)
    png = (b"\x89PNG\r\n\x1a\n" +
           chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) +
           chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))
    path.write_bytes(png)
    print(path)

for name, frame in zip(wifi_names, frames):
    write_png(pathlib.Path("build") / ("wifi-" + name + ".png"), 320, 480,
              (frame[y * 960:(y + 1) * 960] for y in range(480)))
write_png(pathlib.Path("build/wifi-sheet.png"), 320 * len(frames), 480,
          (b"".join(frame[y * 960:(y + 1) * 960] for frame in frames) for y in range(480)))

idle = subprocess.run(["build/idle_shots"], check=True, stdout=subprocess.PIPE).stdout
if len(idle) != frame_size:
    raise ValueError("unexpected idle image size")
write_png(pathlib.Path("build/idle.png"), 320, 480,
          (idle[y * 960:(y + 1) * 960] for y in range(480)))

pair_names = ("preparing", "clock", "ready", "active", "bound", "bound-long",
              "error-storage", "error-resource", "error-network")
pair = subprocess.run(["build/pair_shots"], check=True, stdout=subprocess.PIPE).stdout
if len(pair) != frame_size * len(pair_names):
    raise ValueError("unexpected pairing image size")
pair_frames = [pair[i * frame_size:(i + 1) * frame_size] for i in range(len(pair_names))]
for name, frame in zip(pair_names, pair_frames):
    write_png(pathlib.Path("build") / ("pair-" + name + ".png"), 320, 480,
              (frame[y * 960:(y + 1) * 960] for y in range(480)))
write_png(pathlib.Path("build/pair-sheet.png"), 320 * len(pair_frames), 480,
          (b"".join(frame[y * 960:(y + 1) * 960] for frame in pair_frames)
           for y in range(480)))

voice_names = ("idle", "listening", "thinking", "speaking", "offline", "error",
               "idle-muted", "listening-muted", "thinking-muted", "speaking-muted",
               "offline-muted", "error-muted", "follow-up")
voice = subprocess.run(["build/voice_shots"], check=True, stdout=subprocess.PIPE).stdout
if len(voice) != frame_size * len(voice_names):
    raise ValueError("unexpected voice image size")
voice_frames = [voice[i * frame_size:(i + 1) * frame_size] for i in range(len(voice_names))]
for name, frame in zip(voice_names, voice_frames):
    write_png(pathlib.Path("build") / ("voice-" + name + ".png"), 320, 480,
              (frame[y * 960:(y + 1) * 960] for y in range(480)))
write_png(pathlib.Path("build/voice-sheet.png"), 320 * len(voice_frames), 480,
          (b"".join(frame[y * 960:(y + 1) * 960] for frame in voice_frames)
           for y in range(480)))
