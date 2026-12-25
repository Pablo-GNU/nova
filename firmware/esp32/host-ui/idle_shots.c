#include "ui/idle_view.h"
#include <stdio.h>

static uint16_t pixels[320 * 480];

int main(void)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    idle_view_draw(&c, NULL, 0);
    for (size_t i = 0; i < 320 * 480; i++) {
        unsigned v = pixels[i];
        unsigned char rgb[3] = {
            (unsigned char)(((v >> 11) & 31) * 255 / 31),
            (unsigned char)(((v >> 5) & 63) * 255 / 63),
            (unsigned char)((v & 31) * 255 / 31)
        };
        if (fwrite(rgb, 1, 3, stdout) != 3) return 1;
    }
    return 0;
}
