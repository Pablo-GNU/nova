#ifndef UI_COMIC_DRAW_H
#define UI_COMIC_DRAW_H

#include <stddef.h>
#include <stdint.h>
#include "ui/draw.h"
#include "ui/comic_assets.h"

typedef struct { uint16_t ink, panel, dot, paper, accent, white, warning, stripe; } comic_theme;
extern const comic_theme comic_theme_hood, comic_theme_gentle;

int comic_text_width(const comic_font *font, const char *utf8);
void comic_text(ui_canvas *c, int x, int y, int max_w, const comic_font *font,
                const char *utf8, uint16_t color);
void comic_text_center(ui_canvas *c, int x, int y, int w, const comic_font *font,
                       const char *utf8, uint16_t color);
int comic_text_box(ui_canvas *c, int x, int y, int w, int max_lines, const comic_font *font,
                   const char *utf8, uint16_t color);
int comic_text_lines(const comic_font *font, const char *text, int width,
                     uint64_t *offsets, int max);
void comic_text_lines_draw(ui_canvas *c, int x, int y, int w, int first, int lines,
                           const comic_font *font, const char *text, uint16_t color);
int comic_text_page(const comic_font *font, const char *utf8, int w, int lines, int page,
                    size_t *start, size_t *end);
void comic_text_page_draw(ui_canvas *c, int x, int y, int w, int lines,
                          const comic_font *font, const char *utf8, int page, uint16_t color);

typedef enum { COMIC_NORMAL, COMIC_GREY, COMIC_DIM } comic_effect;
void comic_sprite(ui_canvas *c, int x, int y, const comic_image *image, comic_effect effect);
void comic_icon_draw(ui_canvas *c, int x, int y, const comic_icon *icon, uint16_t color);

void comic_background(ui_canvas *c, const comic_theme *t, int y0, int y1);
void comic_stripes(ui_canvas *c, const comic_theme *t, int y0, int y1);
void comic_bubble(ui_canvas *c, const comic_theme *t, int x, int y, int w, int h, int tail_x,
                  int double_border);
void comic_cloud(ui_canvas *c, const comic_theme *t, int x, int y, int w, int h);
void comic_burst(ui_canvas *c, const comic_theme *t, int x, int y, int w, int h);
typedef enum { COMIC_BUTTON, COMIC_BUTTON_PAPER, COMIC_BUTTON_DISABLED } comic_button_style;
void comic_button(ui_canvas *c, const comic_theme *t, int x, int y, int w, int h,
                  const char *label, comic_button_style style, int pressed);
void comic_meter(ui_canvas *c, uint16_t color, int x, int y, unsigned level);
void comic_arcs(ui_canvas *c, uint16_t color, int x, int y, int mirrored, unsigned phase);
void comic_sparkle(ui_canvas *c, uint16_t color, int x, int y, int size);

#endif
