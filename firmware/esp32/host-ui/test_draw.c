#include "ui/draw.h"
#include <assert.h>
#include <stdint.h>
#include <stdio.h>

int main(void) {
    uint16_t pixels[320 * 480] = {0};
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    ui_rect(&c, -5, 3, 10, 3, 0xffff);
    assert(pixels[3 * 320] == 0xffff);
    assert(pixels[3 * 320 + 4] == 0xffff);
    assert(pixels[3 * 320 + 5] == 0);
    assert(c.dirty_start == 0 && c.dirty_count == 8);
    ui_rect(&c, 319, 479, 50, 50, 0x1234);
    assert(pixels[479 * 320 + 319] == 0x1234);
    assert(c.dirty_start == 0 && c.dirty_count == 480);
    puts("draw clipping and dirty rows: PASS");
    return 0;
}
