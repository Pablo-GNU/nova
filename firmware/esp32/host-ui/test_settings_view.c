#include "ui/settings_view.h"

#include <assert.h>
#include <stdio.h>

static uint16_t pixels[320 * 480 + 2];

int main(void)
{
    settings_view view = {.volume = 70, .network_name = "Casa", .quiet_supported = 1};
    assert(settings_view_hit(214, 351) == SETTINGS_HIT_QUIET);
    assert(settings_view_hit(303, 351) == SETTINGS_HIT_QUIET);
    assert(settings_view_hit(214, 398) == SETTINGS_HIT_QUIET);
    assert(settings_view_hit(303, 398) == SETTINGS_HIT_QUIET);
    assert(settings_view_hit(213, 351) == SETTINGS_HIT_NONE);
    assert(settings_view_hit(304, 398) == SETTINGS_HIT_NONE);
    for (int y = 475; y < 480; y++) {
        for (int x = 0; x < 320; x++) {
            assert(settings_view_hit(x, y) == SETTINGS_HIT_NONE);
        }
    }
    const int points[][2] = {{280, 40}, {246, 100}, {286, 100},
                             {260, 168}, {260, 236}, {260, 305}, {260, 375}};
    for (int i = 0; i < 7; i++) {
        settings_hit expected = (settings_hit)(i + 1);
        assert(settings_view_hit(points[i][0], points[i][1]) == expected);
        int count = 0;
        for (int y = 0; y < 480; y++) {
            for (int x = 0; x < 320; x++) {
                count += settings_view_hit(x, y) == expected;
            }
        }
        const int widths[] = {50, 48, 48, 90, 90, 90, 90};
        assert(count == widths[i] * 48);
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
    for (int theme = 0; theme < 2; theme++) {
        uint64_t hashes[3] = {0};
        view.gentleman = theme;
        view.style_failed = 0;
        for (int state = 0; state < 3; state++) {
            view.quiet_supported = state != 2;
            view.quiet = state == 1;
            settings_view_draw(&c, &view);
            for (int i = 0; i < 320 * 480; i++) {
                hashes[state] = hashes[state] * 33 + pixels[i + 1];
            }
        }
        assert(hashes[0] != hashes[1]);
        assert(hashes[0] != hashes[2]);
        assert(hashes[1] != hashes[2]);
        view.quiet_supported = 1;
        view.quiet = 0;
        view.style_failed = 1;
        settings_view_draw(&c, &view);
        uint64_t failed_hash = 0;
        for (int i = 0; i < 320 * 480; i++) {
            failed_hash = failed_hash * 33 + pixels[i + 1];
        }
        view.style_failed = 0;
        view.quiet_failed = 1;
        settings_view_draw(&c, &view);
        uint64_t quiet_failed_hash = 0;
        for (int i = 0; i < 320 * 480; i++) {
            quiet_failed_hash = quiet_failed_hash * 33 + pixels[i + 1];
        }
        assert(failed_hash != quiet_failed_hash);
        assert(failed_hash != hashes[0]);
        view.quiet_failed = 0;
    }
    puts("settings view: PASS");
    return 0;
}
