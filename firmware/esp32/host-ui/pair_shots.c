#include "ui/pair_view.h"
#include <stdio.h>
#include <string.h>

static uint16_t pixels[320 * 480];
static int gentleman;

static int frame(const pair_view *view)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    pair_view_draw_themed(&c, view, gentleman);
    for (size_t i = 0; i < 320 * 480; i++) {
        unsigned v = pixels[i];
        unsigned char rgb[3] = {
            (unsigned char)(((v >> 11) & 31) * 255 / 31),
            (unsigned char)(((v >> 5) & 63) * 255 / 63),
            (unsigned char)((v & 31) * 255 / 31)
        };
        if (fwrite(rgb, 1, 3, stdout) != 3) return 0;
    }
    return 1;
}

int main(int argc, char **argv)
{
    gentleman = argc == 2 && !strcmp(argv[1], "gentle");
    char long_id[256];
    memset(long_id, 'N', sizeof long_id - 1);
    long_id[sizeof long_id - 1] = 0;
    pair_view v = {
        .screen = PAIR_PREPARING,
        .name = "nova-esp-1234",
        .address = "192.168.50.20:7444",
        .fingerprint = "0123456789abcdef0123456789abcdef0123456789abcdef"
                       "0123456789abcdef0123456789abcdef0123456789abcdef",
        .node_id = "node-1234"
    };
    if (!frame(&v)) return 1;
    v.waiting_clock = 1;
    if (!frame(&v)) return 1;
    v.waiting_clock = 0;
    v.screen = PAIR_READY;
    if (!frame(&v)) return 1;
    v.screen = PAIR_ACTIVE;
    if (!frame(&v)) return 1;
    v.screen = PAIR_BOUND;
    if (!frame(&v)) return 1;
    v.node_id = long_id;
    if (!frame(&v)) return 1;
    v.screen = PAIR_ERROR;
    for (int i = PAIR_VIEW_STORAGE; i <= PAIR_VIEW_NETWORK; i++) {
        v.error_kind = (pair_view_error)i;
        if (!frame(&v)) return 1;
    }
    return 0;
}
