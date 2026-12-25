#include "ui/comic_draw.h"
#include <stdio.h>
#include <string.h>

static uint16_t pixels[320 * 480];
static uint16_t combined_rgb[280 * 280];
static uint8_t combined_alpha[280 * 280];

static void copy_image(const comic_image *image)
{
    for (unsigned y = 0; y < image->h; y++) {
        for (unsigned x = 0; x < image->w; x++) {
            int dx = 35 + image->x + (int)x;
            int dy = 35 + image->y + (int)y;
            if (dx >= 0 && dx < 280 && dy >= 0 && dy < 280) {
                size_t src = (size_t)y * image->w + x;
                size_t dst = (size_t)dy * 280 + dx;
                combined_rgb[dst] = image->rgb[src];
                combined_alpha[dst] = image->alpha[src];
            }
        }
    }
}

static int frame(int gentle)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    const comic_theme *t = gentle ? &comic_theme_gentle : &comic_theme_hood;
    comic_background(&c, t, 0, 480);
    comic_stripes(&c, t, 345, 376);
    if (gentle) {
        memset(combined_rgb, 0, sizeof(combined_rgb));
        memset(combined_alpha, 0, sizeof(combined_alpha));
        copy_image(&comic_gentle_rest);
        copy_image(&comic_gentle_talk2);
        comic_image combined = {280, 280, -35, -35, combined_rgb, combined_alpha};
        comic_sprite(&c, 55, 164, &combined, COMIC_NORMAL);
    } else {
        comic_sprite(&c, 55, 164, &comic_hood_rest, COMIC_NORMAL);
    }
    ui_rect(&c, 0, 0, 320, 48, t->ink);
    comic_sparkle(&c, t->accent, 13, 23, 8);
    comic_text(&c, 31, 12, 100, &comic_font_body, "NOVA", t->accent);
    comic_icon_draw(&c, 273, 12, &comic_icon_gear, t->paper);
    comic_bubble(&c, t, 15, 56, 290, 128, 183, 0);
    comic_text(&c, 30, 75, 270, &comic_font_label, "NOVA · EN CASA", t->ink);
    comic_text(&c, 30, 84, 270, &comic_font_clock, "10:24", t->ink);
    comic_text(&c, 30, 153, 270, &comic_font_body, "Lunes, 18 de marzo", t->ink);
    comic_sparkle(&c, t->paper, 257, 220, 12);
    ui_rect(&c, 0, 376, 320, 104, t->ink);
    comic_button(&c, t, 15, 384, 290, 48, "Hablar", COMIC_BUTTON, 0);
    comic_text(&c, 18, 445, 140, &comic_font_body, "< Vol 70 %", t->paper);
    comic_text(&c, 225, 445, 90, &comic_font_body, "Silenciar", t->paper);
    for (size_t i = 0; i < 320 * 480; i++) {
        uint16_t value = pixels[i];
        unsigned char rgb[3] = {
            (unsigned char)(((value >> 11) & 31) * 255 / 31),
            (unsigned char)(((value >> 5) & 63) * 255 / 63),
            (unsigned char)((value & 31) * 255 / 31)
        };
        if (fwrite(rgb, 1, sizeof(rgb), stdout) != sizeof(rgb)) {
            return 1;
        }
    }
    return 0;
}

int main(void)
{
    return frame(0) || frame(1);
}
