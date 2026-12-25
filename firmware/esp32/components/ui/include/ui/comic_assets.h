#ifndef UI_COMIC_ASSETS_H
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

extern const comic_font comic_font_title;
extern const comic_font comic_font_body;
extern const comic_font comic_font_label;
extern const comic_font comic_font_key;
extern const comic_font comic_font_clock;

/* x and y are relative to the 210x210 artboard avatar slot.
 * Talk images replace the corresponding rest rectangle, including transparent pixels;
 * redraw that rectangle from the background before compositing the patch. */
typedef struct {
    uint16_t w, h;
    int16_t x, y;
    const uint16_t *rgb;
    const uint8_t *alpha;
} comic_image;

extern const comic_image comic_hood_rest;
extern const comic_image comic_hood_listen;
extern const comic_image comic_hood_think0;
extern const comic_image comic_hood_think1;
extern const comic_image comic_hood_think2;
extern const comic_image comic_hood_talk1;
extern const comic_image comic_hood_talk2;
extern const comic_image comic_gentle_rest;
extern const comic_image comic_gentle_listen;
extern const comic_image comic_gentle_think0;
extern const comic_image comic_gentle_think1;
extern const comic_image comic_gentle_think2;
extern const comic_image comic_gentle_talk1;
extern const comic_image comic_gentle_talk2;

typedef struct {
    uint8_t w, h;
    const uint8_t *alpha;
} comic_icon;

extern const comic_icon comic_icon_gear;
extern const comic_icon comic_icon_mic;
extern const comic_icon comic_icon_mic_off;
extern const comic_icon comic_icon_speaker;
extern const comic_icon comic_icon_minus;
extern const comic_icon comic_icon_plus;
extern const comic_icon comic_icon_lock;
extern const comic_icon comic_icon_wifi0;
extern const comic_icon comic_icon_wifi1;
extern const comic_icon comic_icon_wifi2;
extern const comic_icon comic_icon_wifi3;
extern const comic_icon comic_icon_wifi4;
extern const comic_icon comic_icon_phone;
extern const comic_icon comic_icon_back;
extern const comic_icon comic_icon_erase;
extern const comic_icon comic_icon_shift;
extern const comic_icon comic_icon_shift_lock;
extern const comic_icon comic_icon_eye;

#endif
