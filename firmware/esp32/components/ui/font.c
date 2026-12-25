#include "ui/font.h"
#include <stddef.h>
extern const uint32_t ui_codepoints[];
extern const size_t ui_glyph_count;
extern const uint8_t ui_font16[], ui_font24[], ui_font32[];
int ui_font_width(ui_font f) { return f == UI_FONT_16 ? 8 : f == UI_FONT_24 ? 12 : f == UI_FONT_32 ? 16 : 0; }
int ui_font_height(ui_font f) { return f == UI_FONT_16 ? 16 : f == UI_FONT_24 ? 24 : f == UI_FONT_32 ? 32 : 0; }
const uint8_t *ui_glyph(ui_font f, uint32_t cp) {
    const uint8_t *data = f == UI_FONT_16 ? ui_font16 : f == UI_FONT_24 ? ui_font24 : f == UI_FONT_32 ? ui_font32 : NULL;
    if (!data) return NULL;
    size_t lo = 0, hi = ui_glyph_count;
    while (lo < hi) { size_t mid = lo + (hi-lo)/2; if (ui_codepoints[mid] < cp) lo = mid+1; else hi = mid; }
    if (lo == ui_glyph_count || ui_codepoints[lo] != cp) return ui_glyph(f, '?');
    return data + lo * (size_t)((ui_font_width(f)+7)/8 * ui_font_height(f));
}
