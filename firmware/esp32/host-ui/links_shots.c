#include "ui/links_view.h"
#include <stdio.h>

static uint16_t pixels[320 * 480];
int main(void)
{
    ui_canvas c; ui_canvas_init(&c, pixels);
    for (int variant = 0; variant < 19; variant++) for (int theme = 0; theme < 2; theme++) {
        links_view v = {.nova_linked = 1, .tailscale_identity = 1,
            .tailscale_ip = "100.64.0.8", .login_url = "https://login.tailscale.com/a/0123456789abcdef0"};
        if (variant < 6) {
            v.screen = LINKS_HOME;
            if (variant == 0) { v.nova_linked = 0; v.tailscale_identity = 0; }
            else v.tailscale = (settings_tailscale)(variant - 1);
        } else if (variant < 9) {
            v.screen = LINKS_QR;
            if (variant == 6) v.login_url = NULL;
            if (variant == 8) v.tailscale = SETTINGS_TAILSCALE_CONNECTED;
        } else if (variant < 12) {
            v.screen = LINKS_CONFIRM; v.targets = (unsigned)(variant - 8);
        } else if (variant == 12) v.screen = LINKS_BUSY;
        else if (variant < 16) { v.screen = LINKS_FAILED; v.failed = (unsigned)(variant - 12); }
        else { v.screen = LINKS_DONE; v.done = (unsigned)(variant - 15); }
        links_view_draw(&c, &v, theme);
        for (size_t j = 0; j < 320 * 480; j++) {
            uint16_t p = pixels[j];
            unsigned char rgb[3] = {(unsigned char)(((p >> 11) & 31) * 255 / 31),
                                    (unsigned char)(((p >> 5) & 63) * 255 / 63),
                                    (unsigned char)((p & 31) * 255 / 31)};
            if (fwrite(rgb, 1, 3, stdout) != 3) return 1;
        }
    }
    return 0;
}
