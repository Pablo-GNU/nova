#include "ui/qr_view.h"
#include "ui/qrcodegen.h"
#include <limits.h>
#include <string.h>

#define QR_MAX_BYTES 213
static uint8_t work[qrcodegen_BUFFER_LEN_FOR_VERSION(10)];
static uint8_t code[qrcodegen_BUFFER_LEN_FOR_VERSION(10)];
static char cached[QR_MAX_BYTES + 1];
static int valid;

static void clear_bytes(void *p, size_t n) {
    volatile unsigned char *b = p;
    while (n--) *b++ = 0;
}
void qr_view_wipe(void) {
    clear_bytes(cached, sizeof cached);
    clear_bytes(work, sizeof work);
    clear_bytes(code, sizeof code);
    valid = 0;
}
int qr_view_draw(ui_canvas *c, int x, int y, int w, int h, const char *text) {
    if (!c || !text || !*text || w <= 0 || h <= 0) return 0;
    size_t len = 0;
    while (len <= QR_MAX_BYTES && text[len]) len++;
    if (len > QR_MAX_BYTES) return 0;
    if (!valid || strcmp(cached, text) != 0) {
        qr_view_wipe();
        memcpy(work, text, len);
        if (!qrcodegen_encodeBinary(work, len, code, qrcodegen_Ecc_MEDIUM, 1, 10, qrcodegen_Mask_AUTO, false)) {
            qr_view_wipe();
            return 0;
        }
        clear_bytes(work, sizeof work);
        memcpy(cached, text, len + 1);
        valid = 1;
    }
    int n = qrcodegen_getSize(code), modules = n + 8;
    int scale = (w < h ? w : h) / modules;
    if (scale < 3) return 0;
    int size = modules * scale;
    int64_t left = (int64_t)x + (w - size) / 2, top = (int64_t)y + (h - size) / 2;
    if (left < INT_MIN || left + size > INT_MAX || top < INT_MIN || top + size > INT_MAX) return 0;
    ui_rect(c, (int)left, (int)top, size, size, 0xffff);
    for (int row = 0; row < n; row++) for (int col = 0; col < n; col++)
        if (qrcodegen_getModule(code, col, row))
            ui_rect(c, (int)left + (col + 4) * scale, (int)top + (row + 4) * scale, scale, scale, 0);
    return scale;
}
