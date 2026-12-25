#include "ui/pair_view.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
static uint16_t pixels[320 * 480 + 2];
static uint16_t previous[320 * 480];
int main(void)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels + 1);
    pixels[0] = pixels[320 * 480 + 1] = 0x7357;
    pair_view v = {.screen = PAIR_PREPARING};
    pair_view_draw(&c, &v);
    memcpy(previous, pixels + 1, sizeof previous);
    v.screen = PAIR_READY;
    v.name = "nova-esp-1234";
    v.address = "192.168.50.1:7444";
    v.fingerprint = "0123456789abcdef0123456789abcdef0123456789abcdef"
                    "0123456789abcdef0123456789abcdef0123456789abcdef";
    pair_view_draw(&c, &v);
    assert(memcmp(previous, pixels + 1, sizeof previous));
    memcpy(previous, pixels + 1, sizeof previous);
    v.screen = PAIR_ACTIVE;
    pair_view_draw(&c, &v);
    assert(memcmp(previous, pixels + 1, sizeof previous));
    v.screen = PAIR_BOUND;
    v.node_id = "node-id";
    pair_view_draw(&c, &v);
    v.screen = PAIR_ERROR;
    v.error = "No se pudo emparejar";
    pair_view_draw(&c, &v);
    assert(pixels[0] == 0x7357 && pixels[320 * 480 + 1] == 0x7357);
    wifi_rect r = pair_view_retry_rect();
    assert(r.w > 0 && r.h > 0 && r.x >= 0 && r.y >= 0);
    assert(r.x + r.w <= 320 && r.y + r.h <= 480);
    assert(pair_view_retry_hit(r.x, r.y));
    assert(!pair_view_retry_hit(r.x + r.w, r.y));
    puts("pair view: PASS");
    return 0;
}
