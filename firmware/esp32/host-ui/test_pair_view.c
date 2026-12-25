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
    char long_id[256];
    char short_id[28];
    memset(long_id, 'N', 255);
    long_id[255] = 0;
    memset(short_id, 'N', 24);
    memcpy(short_id + 24, "…", 4);
    v.node_id = long_id;
    pair_view_draw(&c, &v);
    memcpy(previous, pixels + 1, sizeof previous);
    ui_rect(&c, 0, 100, 320, 56, 0x0842);
    ui_text(&c, 8, 116, 304, UI_FONT_24, short_id, 0xffff);
    for (int y = 100; y < 156; y++) {
        assert(!memcmp(previous + y * 320, pixels + 1 + y * 320, 320 * sizeof(uint16_t)));
    }
    v.screen = PAIR_ERROR;
    v.error = "No se pudo emparejar";
    pair_view_draw(&c, &v);
    assert(pixels[0] == 0x7357 && pixels[320 * 480 + 1] == 0x7357);
    wifi_rect r = pair_view_retry_rect();
    assert(r.w > 0 && r.h > 0 && r.x >= 0 && r.y >= 0);
    assert(r.x + r.w <= 320 && r.y + r.h <= 480);
    assert(pair_view_retry_hit(r.x, r.y));
    assert(!pair_view_retry_hit(r.x + r.w, r.y));
    assert(ui_text_width(UI_FONT_16, "En Nova, añade esta dirección") <= 304);
    assert(ui_text_width(UI_FONT_16, "Esperando la hora de internet") <= 304);
    for (int e = PAIR_VIEW_STORAGE; e <= PAIR_VIEW_NETWORK; e++) {
        const char *line0 = pair_view_error_line((pair_view_error)e, 0);
        const char *line1 = pair_view_error_line((pair_view_error)e, 1);
        assert(line0 && *line0 && line1);
        assert(ui_text_width(UI_FONT_16, line0) <= 288);
        assert(ui_text_width(UI_FONT_16, line1) <= 288);
    }
    assert(!strcmp(pair_view_error_line(PAIR_VIEW_STORAGE, 0),
                   "No se pudieron leer o guardar"));
    r = pair_view_wifi_rect();
    assert(r.w > 0 && r.h > 0 && r.x >= 0 && r.y >= 0);
    assert(r.x + r.w <= 320 && r.y + r.h <= 480);
    assert(pair_view_wifi_hit(r.x, r.y));
    assert(!pair_view_wifi_hit(r.x + r.w, r.y));
    r = pair_view_accept_rect();
    assert(r.w > 0 && r.h > 0 && r.x >= 0 && r.y >= 0);
    assert(r.x + r.w <= 320 && r.y + r.h <= 480);
    assert(pair_view_accept_hit(r.x, r.y));
    assert(!pair_view_accept_hit(r.x + r.w, r.y));
    v.screen = PAIR_PREPARING;
    v.waiting_clock = 0;
    pair_view_draw(&c, &v);
    memcpy(previous, pixels + 1, sizeof previous);
    v.waiting_clock = 1;
    pair_view_draw(&c, &v);
    assert(memcmp(previous, pixels + 1, sizeof previous));
    pair_touch touch = {0};
    r = pair_view_retry_rect();
    pair_touch_down(&touch, PAIR_ERROR, r.x + 1, r.y + 1);
    assert(pair_touch_up(&touch, PAIR_ERROR, r.x + 1, r.y + 1) == PAIR_BUTTON_RETRY);
    pair_touch_down(&touch, PAIR_ERROR, r.x + 1, r.y + 1);
    assert(pair_touch_up(&touch, PAIR_ERROR, 0, 0) == PAIR_BUTTON_NONE);
    pair_touch_down(&touch, PAIR_ERROR, r.x + 1, r.y + 1);
    assert(pair_touch_up(&touch, PAIR_BOUND, r.x + 1, r.y + 1) == PAIR_BUTTON_NONE);
    r = pair_view_accept_rect();
    pair_touch_down(&touch, PAIR_BOUND, r.x + 1, r.y + 1);
    assert(pair_touch_up(&touch, PAIR_BOUND, r.x + 1, r.y + 1) == PAIR_BUTTON_ACCEPT);
    r = pair_view_wifi_rect();
    pair_touch_down(&touch, PAIR_READY, r.x + 1, r.y + 1);
    assert(pair_touch_up(&touch, PAIR_READY, r.x + 1, r.y + 1) == PAIR_BUTTON_WIFI);
    assert(pair_touch_up(&touch, PAIR_READY, r.x + 1, r.y + 1) == PAIR_BUTTON_NONE);
    puts("pair view: PASS");
    return 0;
}
