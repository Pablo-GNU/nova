#!/usr/bin/env python3
"""Convert bounded Spleen BDF files to deterministic C bitmap tables."""
import pathlib
import re
import sys

WANTED = sorted(set(range(32, 127)) | {ord(c) for c in "áéíóúüñÁÉÍÓÚÜÑ¿¡«»…•"})

def parse(path, width, height):
    with path.open("rb") as f:
        raw = f.read(4_000_001)
    if len(raw) > 4_000_000:
        raise ValueError("BDF too large")
    lines = raw.decode("ascii").splitlines()
    if any(len(line) > 512 for line in lines):
        raise ValueError("BDF line too long")
    box = None
    glyphs = {}
    i = 0
    def numbers(line, name, count):
        parts = line.split()
        if len(parts) != count + 1 or parts[0] != name or any(not re.fullmatch(r"-?[0-9]{1,6}", p) for p in parts[1:]):
            raise ValueError("invalid " + name)
        return tuple(map(int, parts[1:]))
    while i < len(lines):
        line = lines[i]
        if line.startswith("FONTBOUNDINGBOX "):
            box = numbers(line, "FONTBOUNDINGBOX", 4)
            if box[:2] != (width, height) or any(abs(v) > 256 for v in box):
                raise ValueError("invalid font bounding box")
        if line.startswith("STARTCHAR "):
            cp = None
            bbx = None
            i += 1
            while i < len(lines) and lines[i] != "BITMAP":
                if lines[i].startswith("ENCODING "):
                    cp, = numbers(lines[i], "ENCODING", 1)
                    if cp < -1 or cp > 0x10ffff: raise ValueError("invalid encoding")
                if lines[i].startswith("BBX "):
                    bbx = numbers(lines[i], "BBX", 4)
                if lines[i] == "ENDCHAR": raise ValueError("missing bitmap")
                i += 1
            if i == len(lines) or cp is None or bbx is None or box is None: raise ValueError("invalid glyph")
            bw,bh,bx,by = bbx
            if not (0 <= bw <= 256 and 0 <= bh <= 256 and abs(bx) <= 256 and abs(by) <= 256): raise ValueError("invalid BBX")
            i += 1
            rows = []
            nbytes = (bw + 7)//8
            for _ in range(bh):
                if i >= len(lines) or not re.fullmatch(r"[0-9A-Fa-f]{%d}" % (nbytes*2), lines[i]): raise ValueError("invalid bitmap")
                rows.append(int(lines[i],16) if nbytes else 0)
                i += 1
            if i >= len(lines) or lines[i] != "ENDCHAR": raise ValueError("invalid bitmap end")
            if cp in WANTED:
                if cp in glyphs: raise ValueError("duplicate encoding")
                out = bytearray(((width+7)//8)*height)
                for y, row in enumerate(rows):
                    dy = box[3]+height - (by+bh) + y
                    for x in range(bw):
                        dx = bx-box[2]+x
                        if 0 <= dx < width and 0 <= dy < height and row & (1 << (nbytes*8-1-x)):
                            out[dy*((width+7)//8)+dx//8] |= 0x80 >> (dx%8)
                glyphs[cp] = out
        i += 1
    if set(glyphs) != set(WANTED): raise ValueError("missing required glyphs")
    return glyphs

def main():
    if len(sys.argv) != 3: raise SystemExit("usage: bdf2c.py BDF_DIRECTORY OUTPUT")
    directory, output = map(pathlib.Path, sys.argv[1:])
    tables = [parse(directory / ("spleen-%dx%d.bdf" % (w,h)), w,h) for w,h in ((8,16),(12,24),(16,32))]
    result = ["/* Copyright (c) 2018-2026, Frederic Cambus; Spleen source commit 90c18a980b5ceec5522a7b803e14b45753e1acc3. */", "#include <stdint.h>", "#include <stddef.h>", "const uint32_t ui_codepoints[] = {" + ", ".join(hex(c) for c in WANTED) + "};", "const size_t ui_glyph_count = sizeof(ui_codepoints)/sizeof(ui_codepoints[0]);"]
    for name, table in zip(("ui_font16","ui_font24","ui_font32"), tables):
        result.append("const uint8_t %s[] = {" % name)
        for cp in WANTED:
            result.append("    " + ", ".join("0x%02x" % b for b in table[cp]) + ", /* U+%04X */" % cp)
        result.append("};")
    output.write_text("\n".join(result)+"\n", encoding="ascii")

if __name__ == "__main__":
    main()
