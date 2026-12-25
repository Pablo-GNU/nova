#ifndef UI_FONT_H
#define UI_FONT_H
#include <stdint.h>
typedef enum { UI_FONT_16, UI_FONT_24, UI_FONT_32 } ui_font;
const uint8_t *ui_glyph(ui_font font, uint32_t codepoint);
int ui_font_width(ui_font font);
int ui_font_height(ui_font font);
#endif
