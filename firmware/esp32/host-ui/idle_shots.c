#include "ui/idle_view.h"
#include <stdio.h>
#include <string.h>

static uint16_t pixels[320 * 480];

static int frame(int gentleman, int clock, int connected)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    const uint8_t name[] = "Casa";
    idle_view_draw_themed(&c, connected ? name : NULL, connected ? sizeof name - 1 : 0,
                          gentleman, clock);
    for (size_t i = 0; i < 320 * 480; i++) {
        unsigned v = pixels[i];
        unsigned char rgb[3] = {
            (unsigned char)(((v >> 11) & 31) * 255 / 31),
            (unsigned char)(((v >> 5) & 63) * 255 / 63),
            (unsigned char)((v & 31) * 255 / 31)
        };
        if (fwrite(rgb, 1, 3, stdout) != 3) {
            return 0;
        }
    }
    return 1;
}

int main(int argc, char **argv)
{
    if (argc == 2 && !strcmp(argv[1], "sheet")) {
        for (int gentle = 0; gentle < 2; gentle++) {
            if (!frame(gentle, 0, 0) || !frame(gentle, 0, 1) || !frame(gentle, 1, 0)) {
                return 1;
            }
        }
        return 0;
    }
    return frame(0, 0, 0) ? 0 : 1;
}
