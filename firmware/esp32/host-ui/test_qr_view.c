#include "ui/qr_view.h"
#include "ui/qrcodegen.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static uint16_t pixels[320 * 480];
static uint8_t tmp[qrcodegen_BUFFER_LEN_FOR_VERSION(10)], qr[qrcodegen_BUFFER_LEN_FOR_VERSION(10)];
static ui_canvas canvas;
static void clear(void) { for (int i = 0; i < 320 * 480; i++) pixels[i] = 0x1234; ui_canvas_init(&canvas, pixels); }
static void unchanged(void) { for (int i = 0; i < 320 * 480; i++) assert(pixels[i] == 0x1234); }
static void verify(const char *text) {
    size_t len = strlen(text);
    memcpy(tmp, text, len);
    assert(qrcodegen_encodeBinary(tmp, len, qr, qrcodegen_Ecc_MEDIUM, 1, 10, qrcodegen_Mask_AUTO, false));
    int n = qrcodegen_getSize(qr), scale = 288 / (n + 8);
    int left = 16 + (288 - (n + 8) * scale) / 2;
    int top = 70 + (288 - (n + 8) * scale) / 2;
    clear(); assert(qr_view_draw(&canvas, 16, 70, 288, 288, text) == scale);
    for (int y = 0; y < 480; y++) for (int x = 0; x < 320; x++) {
        uint16_t expected = 0x1234;
        if (x >= left && x < left + (n + 8) * scale && y >= top && y < top + (n + 8) * scale) {
            int mx = (x - left) / scale - 4, my = (y - top) / scale - 4;
            expected = qrcodegen_getModule(qr, mx, my) ? 0 : 0xffff;
        }
        assert(pixels[y * 320 + x] == expected);
    }
    for (int fy = 0; fy < 3; fy++) for (int j = 0; j < 7; j++) for (int i = 0; i < 7; i++) {
        int fx = fy == 1 ? n - 7 : 0, yy = fy == 2 ? n - 7 : 0;
        int dark = i == 0 || i == 6 || j == 0 || j == 6 || (i >= 2 && i <= 4 && j >= 2 && j <= 4);
        assert(qrcodegen_getModule(qr, fx + i, yy + j) == dark);
    }
}
int main(void) {
    const char *url = "https://login.tailscale.com/a/0123456789a";
    char longurl[151], too_long[300];
    assert(strlen(url) == 41);
    memset(longurl, 'x', 150); memcpy(longurl, "https://example.com/", 20); longurl[150] = 0;
    memset(too_long, 'x', 299); too_long[299] = 0;
    verify(url); verify(longurl); verify(url); qr_view_wipe(); verify(url);
    clear(); assert(!qr_view_draw(&canvas, 0, 0, 288, 288, NULL)); unchanged();
    assert(!qr_view_draw(&canvas, 0, 0, 288, 288, "")); unchanged();
    assert(!qr_view_draw(&canvas, 0, 0, 288, 288, too_long)); unchanged();
    assert(!qr_view_draw(&canvas, 0, 0, 20, 20, url)); unchanged();
    puts("qr_view: ok"); return 0;
}
