#include "ui/settings_view.h"

#include <stdio.h>

static uint16_t pixels[320 * 480];

int main(void)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    for (int i = 0; i < 20; i++) {
        settings_view v = {.volume = 70, .muted = i == 2,
            .network_name = i == 3 ?
                "Una red con un nombre extraordinariamente largo para comprobar el recorte" :
                "Casa", .gentleman = i == 1, .style_failed = i == 3,
            .quiet_supported = 1};
        if (i >= 4) {
            int state = (i - 4) / 2;
            v.gentleman = (i - 4) % 2;
            v.muted = 0;
            v.style_failed = 0;
            v.quiet_supported = state != 2;
            v.quiet = state == 1;
        }
        if (i >= 10) {
            v.gentleman = (i - 10) % 2;
            v.tailscale = (settings_tailscale)((i - 10) / 2);
            v.tailscale_ip = "100.64.0.8";
            v.tailscale_name = "nova-terminal.tail123456.ts.net.";
            v.quiet_supported = 1;
            v.quiet = 0;
        }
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
