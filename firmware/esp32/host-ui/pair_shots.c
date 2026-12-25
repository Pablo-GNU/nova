#include "ui/pair_view.h"
#include <stdio.h>
static uint16_t pixels[320 * 480];
int main(void)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    pair_view v = {
        .screen = PAIR_READY,
        .name = "nova-esp-1234",
        .address = "192.168.50.20:7444",
        .fingerprint = "0123456789abcdef0123456789abcdef0123456789abcdef"
                       "0123456789abcdef0123456789abcdef0123456789abcdef"
    };
    pair_view_draw(&c, &v);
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
