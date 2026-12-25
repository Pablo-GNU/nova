#include "ui/comic_view.h"

#include <stdio.h>

static uint16_t pixels[320 * 480];

static int frame(int gentleman, comic_screen screen, uint64_t now_ms)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    comic_view view = {0};
    view.screen = screen;
    view.gentleman = gentleman;
    view.volume = 70;
    view.level = 3;
    comic_view_draw(&c, &view, now_ms);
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
            uint64_t now_ms = (screen == COMIC_SPEAKING || screen == COMIC_NOTICE) ? 200 : 0;
            if (frame(gentle, (comic_screen)screen, now_ms)) {
                return 1;
            }
        }
    }
    static const uint64_t thinking[] = {0, 467, 934};
    static const uint64_t speaking[] = {0, 200, 400};
    for (int gentle = 0; gentle < 2; gentle++) {
        for (int index = 0; index < 3; index++) {
            if (frame(gentle, COMIC_THINKING, thinking[index])) {
                return 1;
            }
        }
        for (int index = 0; index < 3; index++) {
            if (frame(gentle, COMIC_SPEAKING, speaking[index])) {
                return 1;
            }
        }
    }
    return 0;
}
