#include "ui/settings_view.h"

#include <stdio.h>

static uint16_t pixels[320 * 480];

int main(void)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    for (int i = 0; i < 4; i++) {
        settings_view v = {70, i == 2, i == 3 ?
            "Una red con un nombre extraordinariamente largo para comprobar el recorte" : "Casa",
            i == 1, i == 3, SETTINGS_HIT_NONE};
        settings_view_draw(&c, &v);
        for (size_t j = 0; j < 320 * 480; j++) {
            uint16_t p = pixels[j];
            unsigned char rgb[3] = {(unsigned char)(((p >> 11) & 31) * 255 / 31),
                                    (unsigned char)(((p >> 5) & 63) * 255 / 63),
                                    (unsigned char)((p & 31) * 255 / 31)};
            if (fwrite(rgb, 1, 3, stdout) != 3) {
                return 1;
            }
        }
    }
    return 0;
}
