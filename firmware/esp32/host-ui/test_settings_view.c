#include "ui/settings_view.h"

#include <assert.h>
#include <stdio.h>

static uint16_t pixels[320 * 480 + 2];

int main(void)
{
    settings_view view = {70, 0, "Casa", 0, 0, SETTINGS_HIT_NONE};
    const int points[][2] = {{280, 40}, {246, 100}, {286, 100},
                             {260, 168}, {260, 236}, {260, 305}};
    for (int i = 0; i < 6; i++) {
        settings_hit expected = (settings_hit)(i + 1);
        assert(settings_view_hit(points[i][0], points[i][1]) == expected);
        int count = 0;
        for (int y = 0; y < 480; y++) {
            for (int x = 0; x < 320; x++) {
                count += settings_view_hit(x, y) == expected;
            }
        }
        assert(count >= 48 * 48);
    }
    assert(settings_view_hit(-1, 0) == SETTINGS_HIT_NONE);
    assert(settings_view_hit(320, 0) == SETTINGS_HIT_NONE);
    ui_canvas c;
    ui_canvas_init(&c, pixels + 1);
    pixels[0] = 0x7357;
    pixels[320 * 480 + 1] = 0x7357;
    for (int theme = 0; theme < 2; theme++) {
        for (int failed = 0; failed < 2; failed++) {
            view.gentleman = theme;
            view.style_failed = failed;
            settings_view_draw(&c, &view);
            assert(pixels[0] == 0x7357 && pixels[320 * 480 + 1] == 0x7357);
        }
    }
    puts("settings view: PASS");
    return 0;
}
