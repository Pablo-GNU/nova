#!/usr/bin/env python3
"""Generate deterministic comic UI assets from the locally supplied sources."""

from pathlib import Path
import argparse
import math
import shutil
import struct

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont
from fontTools.ttLib import TTFont

ROOT = Path(__file__).resolve().parents[3]
UI = ROOT / "firmware/esp32/components/ui"
OUT = UI / "assets"
FONTDIR = ROOT / "target/ui-assets/fonts"
CHARS = ("".join(chr(i) for i in range(32, 127)) +
         "ñÑáéíóúüçÁÉÍÓÚÜÇ¿¡€ºª·°´«»›…•àèìòùâêôãõäëïöûîœŒ" +
         "ÀÈÌÒÙÂÊÔÃÕÄËÏÖÛÎ")
FONTS = (("title", 22, CHARS, "ExtraBold"), ("body", 16, CHARS, "Bold"),
         ("label", 10, CHARS, "Bold"), ("key", 16, CHARS, "ExtraBold"),
         ("clock", 68, "0123456789:", "Black"))
ICONS = ("gear", "mic", "mic_off", "speaker", "minus", "plus", "lock", "wifi0",
         "wifi1", "wifi2", "wifi3", "wifi4", "phone", "back", "erase", "shift",
         "shift_lock", "eye")


def array(name, ctype, values, per_line=16):
    lines = [f"const {ctype} {name}[] = {{"]
    for i in range(0, len(values), per_line):
        lines.append("    " + ", ".join(str(v) for v in values[i:i + per_line]) + ",")
    lines.append("};")
    return "\n".join(lines)


def pack_alpha4(image):
    packed = bytearray()
    for y in range(image.height):
        for x in range(0, image.width, 2):
            high = (image.getpixel((x, y)) * 15 + 127) // 255
            low = ((image.getpixel((x + 1, y)) * 15 + 127) // 255
                   if x + 1 < image.width else 0)
            packed.append(high * 16 + low)
    return bytes(packed)


def rgb565(r, g, b):
    return ((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3)


def difference_box(first, second):
    channels = ImageChops.difference(first, second).split()
    diff = channels[0]
    for channel in channels[1:]:
        diff = ImageChops.lighter(diff, channel)
    return diff.getbbox()


def generate_fonts():
    header = '''#ifndef UI_COMIC_ASSETS_H
#define UI_COMIC_ASSETS_H

#include <stdint.h>

typedef struct {
    uint32_t codepoint;
    uint32_t offset;
    uint8_t w, h;
    int8_t x, y;
    uint8_t advance;
} comic_glyph;

typedef struct {
    const comic_glyph *glyphs;
    uint16_t count;
    const uint8_t *bits;
    uint8_t ascent, line_height;
} comic_font;

'''
    for name, _, _, _ in FONTS:
        header += f"extern const comic_font comic_font_{name};\n"
    header += '''
/* x and y are relative to the 210x210 artboard avatar slot.
 * Talk images replace the corresponding rest rectangle, including transparent pixels;
 * redraw that rectangle from the background before compositing the patch. */
typedef struct {
    uint16_t w, h;
    int16_t x, y;
    const uint16_t *rgb;
    const uint8_t *alpha;
} comic_image;

'''
    for who in ("hood", "gentle"):
        for pose in ("rest", "listen", "think0", "think1", "think2", "talk1", "talk2"):
            header += f"extern const comic_image comic_{who}_{pose};\n"
    header += '''
typedef struct {
    uint8_t w, h;
    const uint8_t *alpha;
} comic_icon;

'''
    for icon in ICONS:
        header += f"extern const comic_icon comic_icon_{icon};\n"
    header += "\n#endif\n"
    (UI / "include/ui/comic_assets.h").write_text(header, encoding="utf-8")
    output = ['#include "ui/comic_assets.h"', '']
    total = 0
    for name, size, characters, weight in FONTS:
        path = FONTDIR / f"NotoSans-{weight}.ttf"
        cmap = TTFont(path).getBestCmap()
        missing = sorted({ord(c) for c in characters} - set(cmap))
        if missing:
            raise ValueError(f"Missing glyphs in {path.name}: {missing}")
        font = ImageFont.truetype(str(path), size)
        ascent, descent = font.getmetrics()
        bits = []
        glyphs = []
        for char in sorted(set(characters)):
            left, top, right, bottom = font.getbbox(char)
            width = right - left
            height = bottom - top
            image = Image.new("L", (max(width, 1), max(height, 1)))
            ImageDraw.Draw(image).text((-left, -top), char, font=font, fill=255)
            offset = len(bits)
            if width and height:
                bits.extend(pack_alpha4(image))
            advance = round(font.getlength(char)) + (1 if name == "label" else 0)
            glyphs.append(f"    {{{ord(char)}, {offset}, {width}, {height}, "
                          f"{left}, {top}, {advance}}},")
        output.append(array(f"comic_{name}_bits", "uint8_t", bits))
        output.append(f"const comic_glyph comic_{name}_glyphs[] = {{\n" +
                      "\n".join(glyphs) + "\n};")
        output.append(f"const comic_font comic_font_{name} = {{comic_{name}_glyphs, "
                      f"{len(glyphs)}, comic_{name}_bits, {ascent}, {size + 2}}};")
        total += len(bits) + 16 * len(glyphs)
        print(f"font {name}: {len(bits)} bitmap bytes, {len(glyphs)} glyphs")
    (OUT / "comic_fonts.c").write_text("\n\n".join(output) + "\n", encoding="utf-8")
    return total


def avatar_layer(name):
    path = ROOT / "apps/nova-control/dist/assets" / (name + ".png")
    layer = Image.open(path).convert("RGBA")
    layer.thumbnail((210, 210), Image.Resampling.LANCZOS)
    canvas = Image.new("RGBA", (280, 280))
    canvas.alpha_composite(layer, ((280 - layer.width) // 2, (280 - layer.height) // 2))
    return canvas


def avatar(who, mouth=0):
    if who == "hood":
        image = avatar_layer("avatar-base")
        if mouth:
            image.alpha_composite(avatar_layer("avatar-mouth-open"))
        jaw = avatar_layer("avatar-jaw")
        image.alpha_composite(jaw, (0, mouth * 2))
        return image
    image = avatar_layer("gentleman-eyes")
    moustache = avatar_layer("gentleman-moustache")
    if mouth:
        mask = moustache.getchannel("A").filter(ImageFilter.MaxFilter(5))
        image.putalpha(ImageChops.subtract(image.getchannel("A"), mask))
        for y in range(130, image.height):
            for x in range(140):
                r, g, b, a = image.getpixel((x, y))
                if r > 150 and r > g * 1.6 and b > g * 1.2:
                    image.putpixel((x, y), (r, g, b, 0))
        moustache = moustache.rotate(mouth * 3.5, resample=Image.Resampling.BICUBIC,
                                     center=(140, 144.2))
    image.alpha_composite(moustache)
    if mouth:
        draw = ImageDraw.Draw(image)
        draw.rounded_rectangle((125, 191, 154, 212), radius=8, fill=(6, 4, 7, 255))
        draw.rounded_rectangle((128, 194, 151, 209), radius=6, fill=(45, 16, 29, 255))
    return image


def generate_avatars():
    output = ['#include "ui/comic_assets.h"',
              '#ifndef COMIC_AVATAR_BIN',
              '#error "COMIC_AVATAR_BIN must name the avatar binary"',
              '#endif',
              'extern const unsigned char comic_avatar_data[];',
              '__asm__(".pushsection .rodata\\n"',
              '        ".balign 4\\n"',
              '        ".global comic_avatar_data\\n"',
              '        "comic_avatar_data:\\n"',
              '        ".incbin \\\"" COMIC_AVATAR_BIN "\\\"\\n"',
              '        ".popsection\\n");']
    blob = bytearray()
    total = 0
    for who in ("hood", "gentle"):
        rest = avatar(who)
        poses = {"rest": rest}
        large = rest.resize((314, 314), Image.Resampling.LANCZOS)
        listen = Image.new("RGBA", (280, 280))
        listen.alpha_composite(large, (-17, -5))
        poses["listen"] = listen
        for i, angle in enumerate((-7, -9.5, -12)):
            poses[f"think{i}"] = rest.rotate(-angle, resample=Image.Resampling.BICUBIC,
                                               center=(140, 161))
        poses["talk1"] = avatar(who, 1)
        poses["talk2"] = avatar(who, 2)
        for pose, image in poses.items():
            if pose.startswith("talk"):
                box = difference_box(image, rest)
            else:
                box = image.getchannel("A").getbbox()
            if not box:
                raise ValueError(f"Empty image: {who} {pose}")
            cropped = image.crop(box)
            pixels = list(cropped.get_flattened_data())
            if len(blob) % 2:
                blob.append(0)
            rgb_offset = len(blob)
            for r, g, b, _ in pixels:
                blob.extend(struct.pack("<H", rgb565(r, g, b)))
            alpha_offset = len(blob)
            blob.extend(a for _, _, _, a in pixels)
            name = f"comic_{who}_{pose}"
            output.append(f"const comic_image {name} = {{\n"
                          f"    {cropped.width}, {cropped.height}, {box[0] - 35}, "
                          f"{box[1] - 35},\n"
                          f"    (const uint16_t *)(comic_avatar_data + {rgb_offset}),\n"
                          f"    comic_avatar_data + {alpha_offset}\n}};")
            size = len(pixels) * 3
            total += size
            print(f"avatar {who} {pose}: {cropped.width}x{cropped.height}, {size} bytes")
    (OUT / "comic_avatars.c").write_text("\n\n".join(output) + "\n", encoding="utf-8")
    (OUT / "comic_avatars.bin").write_bytes(blob)
    return len(blob)


def icon_image(name):
    image = Image.new("L", (192, 192))
    draw = ImageDraw.Draw(image)

    def line(points, width=2):
        draw.line([(round(x * 8), round(y * 8)) for x, y in points],
                  fill=255, width=width * 8, joint="curve")

    def ellipse(box, width=2, fill=None):
        draw.ellipse(tuple(round(v * 8) for v in box), fill=fill,
                     outline=255, width=width * 8)

    def rect(box, width=2, fill=None):
        draw.rectangle(tuple(round(v * 8) for v in box), fill=fill,
                       outline=255, width=width * 8)

    if name == "gear":
        ellipse((5, 5, 19, 19), 3)
        ellipse((10, 10, 14, 14), 2)
        for angle in range(0, 360, 45):
            a = math.radians(angle)
            line([(12 + 8 * math.cos(a), 12 + 8 * math.sin(a)),
                  (12 + 10 * math.cos(a), 12 + 10 * math.sin(a))], 3)
    elif name in ("mic", "mic_off"):
        draw.rounded_rectangle((72, 16, 120, 112), radius=24, outline=255, width=20)
        draw.arc((40, 55, 152, 157), 0, 180, fill=255, width=18)
        line([(12, 19), (12, 22)], 2)
        line([(8, 22), (16, 22)], 2)
        if name == "mic_off":
            line([(3, 3), (21, 21)], 3)
    elif name == "speaker":
        draw.polygon([(16, 72), (48, 72), (96, 32), (96, 160), (48, 120),
                      (16, 120)], fill=255)
        draw.arc((60, 40, 168, 152), 300, 60, fill=255, width=18)
    elif name in ("minus", "plus"):
        line([(4, 12), (20, 12)], 3)
        if name == "plus":
            line([(12, 4), (12, 20)], 3)
    elif name == "lock":
        draw.arc((48, 16, 144, 128), 180, 360, fill=255, width=20)
        rect((5, 10, 19, 21), 3)
        ellipse((11, 14, 13, 16), 1, 255)
    elif name.startswith("wifi"):
        level = int(name[-1])
        for i in range(1, level + 1):
            radius = 3 + i * 2
            draw.arc(((12-radius)*8, (20-radius)*8, (12+radius)*8, (20+radius)*8),
                     225, 315, fill=255, width=10)
        ellipse((11, 19, 13, 21), 1, 255)
        if level == 0:
            line([(4, 5), (20, 21)], 2)
    elif name == "phone":
        rect((6, 2, 18, 22), 2)
        line([(10, 19), (14, 19)], 2)
    elif name == "back":
        line([(20, 12), (4, 12), (11, 5)], 3)
        line([(4, 12), (11, 19)], 3)
    elif name == "erase":
        line([(9, 4), (21, 4), (21, 20), (9, 20), (2, 12), (9, 4)], 2)
        line([(11, 9), (17, 15)], 2)
        line([(17, 9), (11, 15)], 2)
    elif name in ("shift", "shift_lock"):
        line([(4, 11), (12, 3), (20, 11), (16, 11), (16, 18),
              (8, 18), (8, 11), (4, 11)], 2)
        if name == "shift_lock":
            line([(7, 21), (17, 21)], 2)
    elif name == "eye":
        draw.arc((16, 40, 176, 152), 195, 345, fill=255, width=18)
        draw.arc((16, 40, 176, 152), 15, 165, fill=255, width=18)
        ellipse((9, 9, 15, 15), 2, 255)
    return image.resize((24, 24), Image.Resampling.LANCZOS)


def generate_icons():
    output = ['#include "ui/comic_assets.h"']
    for icon in ICONS:
        pixels = list(icon_image(icon).get_flattened_data())
        name = f"comic_icon_{icon}"
        output.append(array(name + "_alpha", "uint8_t", pixels))
        output.append(f"const comic_icon {name} = {{24, 24, {name}_alpha}};")
    (OUT / "comic_icons.c").write_text("\n\n".join(output) + "\n", encoding="utf-8")
    print(f"icons: {len(ICONS)} x 576 = {len(ICONS) * 576} bytes")


def contact_sheet():
    sheet = Image.new("RGB", (7 * 250, 2 * 300 + 110), (38, 24, 61))
    draw = ImageDraw.Draw(sheet)
    labels = ("rest", "listen", "think0", "think1", "think2", "talk1", "talk2")
    for row, who in enumerate(("hood", "gentle")):
        rest = avatar(who)
        for col, pose in enumerate(labels):
            if pose == "listen":
                scaled = rest.resize((314, 314), Image.Resampling.LANCZOS)
                image = Image.new("RGBA", (280, 280))
                image.alpha_composite(scaled, (-17, -5))
            elif pose.startswith("think"):
                angle = (7, 9.5, 12)[int(pose[-1])]
                image = rest.rotate(angle, resample=Image.Resampling.BICUBIC,
                                    center=(140, 161))
            elif pose.startswith("talk"):
                image = avatar(who, int(pose[-1]))
            else:
                image = rest
            image.thumbnail((240, 240), Image.Resampling.LANCZOS)
            x, y = col * 250 + 5, row * 300 + 25
            sheet.paste(image, (x, y), image)
            draw.text((x, y - 18), who + " " + pose, fill="white")
    for i, name in enumerate(ICONS):
        x = i * 95 + 10
        icon = icon_image(name).resize((48, 48), Image.Resampling.NEAREST)
        sheet.paste((188, 246, 106), (x, 620, x + 48, 668), icon)
        draw.text((x, 675), name, fill="white")
    sheet.save("/tmp/comic-assets.png")
    print("sheet: /tmp/comic-assets.png")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--sheet", action="store_true")
    args = parser.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    fonts = generate_fonts()
    avatars = generate_avatars()
    generate_icons()
    icons = len(ICONS) * 576
    print(f"size table: fonts {fonts}, avatars {avatars}, icons {icons}, "
          f"total {fonts + avatars + icons} bytes (excluding descriptors)")
    shutil.copyfile(FONTDIR / "NotoSans-OFL.txt", OUT / "OFL.txt")
    if args.sheet:
        contact_sheet()


if __name__ == "__main__":
    main()
