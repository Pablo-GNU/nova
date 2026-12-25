#include "ui/name_text.h"
#include "ui/font.h"

/* Copy only complete UTF-8 glyphs supported by the font; replace all others. */
void ui_name_text(char out[129], const uint8_t *bytes, size_t len)
{
    size_t i = 0, n = 0;
    while (i < len) {
        unsigned b = bytes[i];
        uint32_t cp = b;
        size_t count = 1;
        if (b >= 0xc2 && b <= 0xdf) {
            cp = b & 31;
            count = 2;
        } else if (b >= 0xe0 && b <= 0xef) {
            cp = b & 15;
            count = 3;
        } else if (b >= 0xf0 && b <= 0xf4) {
            cp = b & 7;
            count = 4;
        } else if (b < 32 || b >= 127) {
            cp = '?';
        }
        int valid = i + count <= len;
        for (size_t j = 1; valid && j < count; j++) {
            if ((bytes[i + j] & 0xc0) != 0x80) valid = 0;
            else cp = (cp << 6) | (bytes[i + j] & 63);
        }
        if (valid && count > 1 &&
            ((count == 2 && cp < 0x80) || (count == 3 && cp < 0x800) ||
             (count == 4 && cp < 0x10000) || (cp >= 0xd800 && cp <= 0xdfff) ||
             cp > 0x10ffff)) valid = 0;
        if (!valid || (cp != '?' && ui_glyph(UI_FONT_24, cp) == ui_glyph(UI_FONT_24, '?'))) {
            out[n++] = '?';
            i += valid ? count : 1;
        } else if (count == 1 && cp == '?' && b != '?') {
            out[n++] = '?';
            i++;
        } else {
            for (size_t j = 0; j < count; j++) out[n++] = (char)bytes[i++];
        }
    }
    out[n] = 0;
}

