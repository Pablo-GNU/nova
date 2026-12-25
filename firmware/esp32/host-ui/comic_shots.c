#include "ui/comic_view.h"

#include <stdio.h>

static uint16_t pixels[320 * 480];

static int frame(int gentleman, comic_screen screen)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    comic_view view = {0};
    view.screen = screen;
    view.gentleman = gentleman;
    view.volume = 70;
    view.level = 3;
    comic_view_draw(&c, &view, 0);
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
    for (int gentle = 0; gentle < 2; gentle++) {
        for (int screen = COMIC_IDLE; screen <= COMIC_NIGHT; screen++) {
            if (frame(gentle, (comic_screen)screen)) {
                return 1;
            }
        }
    }
    return 0;
}
