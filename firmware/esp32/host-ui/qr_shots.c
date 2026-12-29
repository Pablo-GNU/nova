#include "ui/qr_view.h"
#include <stdio.h>
static uint16_t pixels[320 * 480];
int main(void) {
    ui_canvas c; ui_canvas_init(&c, pixels);
    int scale = qr_view_draw(&c, 16, 96, 288, 288, "https://login.tailscale.com/a/0123456789abcdef0");
    if (!scale) return 1;
    FILE *f = fopen("build/qr-login.ppm", "wb");
    if (!f) return 1;
    if (fprintf(f, "P6\n320 480\n255\n") < 0) return 1;
    for (int i = 0; i < 320 * 480; i++) {
        unsigned v = pixels[i];
        unsigned char rgb[3] = { (unsigned char)(((v >> 11) & 31) * 255 / 31), (unsigned char)(((v >> 5) & 63) * 255 / 63), (unsigned char)((v & 31) * 255 / 31) };
        if (fwrite(rgb, 1, 3, f) != 3) return 1;
    }
    if (fclose(f)) return 1;
    printf("qr-login: %d pixels/module\n", scale);
    return 0;
}
