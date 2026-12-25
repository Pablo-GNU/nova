#ifndef UI_DRAW_H
#define UI_DRAW_H

#include <stdint.h>
#include "ui/font.h"

typedef struct {
    uint16_t *pixels;
    int stride;
    int dirty_start;
    int dirty_count;
    /* Half-open drawing bounds; initialized to the whole canvas. */
    int clip_left, clip_top, clip_right, clip_bottom;
} ui_canvas;

void ui_canvas_init(ui_canvas *canvas, uint16_t *pixels);
/* stride is the number of pixels per row and must be at least 320. */
void ui_canvas_init_stride(ui_canvas *canvas, uint16_t *pixels, int stride);
/* Mark nonempty, already-clipped rows dirty. */
void ui_canvas_dirty_rows(ui_canvas *canvas, int top, int bottom);
void ui_rect(ui_canvas *canvas, int x, int y, int width, int height, uint16_t color);
int ui_text_width(ui_font font, const char *utf8);
void ui_text(ui_canvas *canvas, int x, int y, int max_w, ui_font font, const char *utf8, uint16_t color);
void ui_text_centered(ui_canvas *canvas, int x, int y, int w, int h, ui_font font, const char *text, uint16_t color);
void ui_round_rect(ui_canvas *canvas, int x, int y, int w, int h, int radius, uint16_t color);

#endif
