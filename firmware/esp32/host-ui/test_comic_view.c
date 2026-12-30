#include "ui/comic_view.h"
#include "ui/comic_draw.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

static void scroll_test(void)
{
    static uint16_t actual[320 * 480];
    static uint16_t expected[320 * 480];
    static uint16_t previous[320 * 480];
    const char *text = "Primera línea\nSegunda línea\nTercera línea\nCuarta línea\nQuinta línea";
    for (int gentle = 0; gentle < 2; gentle++) {
        for (int muted = 0; muted < 2; muted++) {
            for (int screen = COMIC_SPEAKING; screen <= COMIC_NOTICE; screen += 2) {
                comic_view v = {0};
                v.screen = (comic_screen)screen;
                v.gentleman = gentle;
                v.muted = muted;
                v.body = text;
                ui_canvas a;
                ui_canvas b;
                ui_canvas_init(&a, actual);
                ui_canvas_init(&b, expected);
                comic_view_draw(&a, &v, 0);
                assert(comic_view_hit(&v, 30, muted ? 130 : 90) == COMIC_HIT_NONE);
                int values[] = {1, 2, 9};
                for (int i = 0; i < 3; i++) {
                    memcpy(previous, actual, sizeof(actual));
                    v.first_line = values[i];
                    a.dirty_count = 0;
                    int y0;
                    int y1;
                    assert(comic_view_scroll(&a, &v, 0, &y0, &y1));
                    comic_view_draw(&b, &v, 0);
                    assert(memcmp(actual, expected, sizeof(actual)) == 0);
                    assert(y0 >= (muted ? 92 : 56));
                    assert(y1 <= (muted ? 204 : 168));
                    for (int y = 0; y < 480; y++) {
                        if (y < y0 || y >= y1) {
                            assert(memcmp(previous + y * 320, actual + y * 320,
                                          320 * sizeof(uint16_t)) == 0);
                        }
                    }
                }
            }
        }
    }
}

static void pages_and_hits(void)
{
    comic_view v = {0};
    v.screen = COMIC_SPEAKING;
    v.body = "Hola";
    assert(comic_view_hit(&v, 30, 80) == COMIC_HIT_NONE);
    v.body = "Una respuesta larga con palabras y acentos: mañana volveré a casa. "
             "Una respuesta larga con palabras y acentos: mañana volveré a casa. "
             "Una respuesta larga con palabras y acentos: mañana volveré a casa. "
             "Una respuesta larga con palabras y acentos: mañana volveré a casa. "
             "Una respuesta larga con palabras y acentos: mañana volveré a casa.";
    assert(comic_view_hit(&v, 30, 80) == COMIC_HIT_NONE);
    assert(comic_view_hit(&v, 290, 160) == COMIC_HIT_NONE);
    assert(comic_view_hit(&v, 290, 192) == COMIC_HIT_NONE);
    assert(comic_view_hit(&v, 30, 180) == COMIC_HIT_NONE);
    assert(comic_view_hit(&v, 290, 193) == COMIC_HIT_NONE);
    v.screen = COMIC_NOTICE;
    assert(comic_view_hit(&v, 30, 80) == COMIC_HIT_NONE);
    for (int screen = COMIC_IDLE; screen <= COMIC_ERROR; screen++) {
        v.screen = (comic_screen)screen;
        assert(comic_view_hit(&v, 20, 400) == COMIC_HIT_ACTION);
        assert(comic_view_hit(&v, 10, 455) == COMIC_HIT_VOLUME);
        assert(comic_view_hit(&v, 106, 432) == COMIC_HIT_VOLUME);
        assert(comic_view_hit(&v, 107, 432) == COMIC_HIT_SILENCE);
        assert(comic_view_hit(&v, 213, 479) == COMIC_HIT_SILENCE);
        assert(comic_view_hit(&v, 214, 479) == COMIC_HIT_MUTE);
        assert(comic_view_hit(&v, 300, 455) == COMIC_HIT_MUTE);
        assert(comic_view_hit(&v, 300, 20) == COMIC_HIT_SETTINGS);
        assert(comic_view_hit(&v, -1, 0) == COMIC_HIT_NONE);
        assert(comic_view_hit(&v, 320, 0) == COMIC_HIT_NONE);
    }
    v.screen = COMIC_NIGHT;
    assert(comic_view_hit(&v, 0, 0) == COMIC_HIT_ACTION);
    assert(comic_view_hit(&v, 319, 479) == COMIC_HIT_ACTION);
    assert(comic_view_hit(&v, 320, 479) == COMIC_HIT_NONE);
}

static void animation_test(void)
{
    static uint16_t before[320 * 480];
    static uint16_t animated[320 * 480];
    static uint16_t expected[320 * 480];
    static const uint64_t times[] = {0, 199, 200, 466, 467, 934, 1400, 1500,
                                     5999, 6000, 6200};
    char long_text[1001];
    for (int i = 0; i < 1000; i += 2) {
        long_text[i] = (char)0xc3;
        long_text[i + 1] = (char)0xa9;
    }
    long_text[1000] = 0;
    const char *reply = "Mañana volveré a casa con muchas cosas para toda la familia. "
                        "Mañana volveré a casa con muchas cosas para toda la familia. "
                        "Mañana volveré a casa con muchas cosas para toda la familia. "
                        "Mañana volveré a casa con muchas cosas para toda la familia.";
    for (int gentle = 0; gentle < 2; gentle++) {
        for (int screen = COMIC_IDLE; screen <= COMIC_NIGHT; screen++) {
            comic_view v = {0};
            v.gentleman = gentle;
            v.screen = (comic_screen)screen;
            v.level = 3;
            for (int variant = 0; variant < 5; variant++) {
                v.muted = variant >= 2;
                if (screen == COMIC_SPEAKING || screen == COMIC_NOTICE) {
                    v.body = variant == 0 ? "café" : (variant == 2 ? "" : reply);
                    if (variant == 4) {
                        v.body = long_text;
                    }
                }
                for (size_t i = 1; i < sizeof(times) / sizeof(times[0]); i++) {
                    ui_canvas a;
                    ui_canvas b;
                    ui_canvas_init(&a, animated);
                    ui_canvas_init(&b, expected);
                    comic_view_draw(&a, &v, times[i - 1]);
                    memcpy(before, animated, sizeof(before));
                    a.dirty_count = 0;
                    int changed = comic_view_animate(&a, &v, times[i - 1], times[i]);
                    comic_view_draw(&b, &v, times[i]);
                    assert(memcmp(animated, expected, sizeof(expected)) == 0);
                    assert(changed == (memcmp(before, expected, sizeof(expected)) != 0));
                    if (changed) {
                        assert(a.dirty_count > 0 && a.dirty_count < 480);
                        int top = 52;
                        int bottom = 352;
                        if (screen == COMIC_IDLE) {
                            top = 208;
                            bottom = 236;
                        } else if (screen == COMIC_LISTENING || screen == COMIC_FOLLOW_UP) {
                            top = 200;
                            bottom = 252;
                        } else if (screen == COMIC_THINKING) {
                            top = 48;
                            bottom = 376;
                        }
                        assert(a.dirty_start >= top);
                        assert(a.dirty_start + a.dirty_count <= bottom);
                        for (int y = 0; y < 480; y++) {
                            if (y < a.dirty_start || y >= a.dirty_start + a.dirty_count) {
                                assert(memcmp(before + y * 320, animated + y * 320,
                                              320 * sizeof(uint16_t)) == 0);
                            }
                        }
                    } else {
                        assert(a.dirty_count == 0);
                    }
                }
            }
        }
    }
}

static void animation_guard_test(void)
{
    static uint16_t pixels[322 * 482];
    char text[1001];
    for (int i = 0; i < 1000; i += 2) {
        text[i] = (char)0xc3;
        text[i + 1] = (char)0xa9;
    }
    text[1000] = 0;
    for (int gentle = 0; gentle < 2; gentle++) {
        for (int screen = COMIC_IDLE; screen <= COMIC_NIGHT; screen++) {
            for (size_t i = 0; i < sizeof(pixels) / sizeof(pixels[0]); i++) {
                pixels[i] = 0x1357;
            }
            ui_canvas c;
            ui_canvas_init_stride(&c, &pixels[323], 322);
            comic_view v = {0};
            v.screen = (comic_screen)screen;
            v.gentleman = gentle;
            v.muted = 1;
            v.body = text;
            comic_view_draw(&c, &v, 0);
            c.dirty_count = 0;
            comic_view_animate(&c, &v, 0, 6200);
            for (int y = 0; y < 482; y++) {
                assert(pixels[y * 322] == 0x1357);
                assert(pixels[y * 322 + 321] == 0x1357);
            }
            for (int x = 0; x < 322; x++) {
                assert(pixels[x] == 0x1357);
                assert(pixels[481 * 322 + x] == 0x1357);
            }
        }
    }
}

static void empty_defaults_test(void)
{
    static uint16_t actual[320 * 480];
    static uint16_t expected[320 * 480];
    ui_canvas a;
    ui_canvas b;
    ui_canvas_init(&a, actual);
    ui_canvas_init(&b, expected);
    for (int screen = COMIC_IDLE; screen <= COMIC_NIGHT; screen++) {
        comic_view empty = {0};
        comic_view explicit = {0};
        empty.screen = (comic_screen)screen;
        explicit.screen = empty.screen;
        if (screen == COMIC_IDLE || screen == COMIC_NIGHT) {
            explicit.time = "--:--";
            explicit.date = "";
        } else if (screen == COMIC_LISTENING) {
            explicit.title = "Te escucho";
            explicit.body = "Habla cuando quieras.";
        } else if (screen == COMIC_SPEAKING || screen == COMIC_NOTICE) {
            explicit.body = "···";
        } else if (screen == COMIC_ERROR) {
            explicit.body = "Inténtalo de nuevo.";
        }
        comic_view_draw(&a, &empty, 0);
        comic_view_draw(&b, &explicit, 0);
        assert(memcmp(actual, expected, sizeof(actual)) == 0);
    }
}

static void talking_composition_test(void)
{
    static uint16_t actual[320 * 480];
    static uint16_t expected[320 * 480];
    for (int gentle = 0; gentle < 2; gentle++) {
        const comic_theme *theme = gentle ? &comic_theme_gentle : &comic_theme_hood;
        const comic_image *rest = gentle ? &comic_gentle_rest : &comic_hood_rest;
        const comic_image *patches[] = {
            gentle ? &comic_gentle_talk1 : &comic_hood_talk1,
            gentle ? &comic_gentle_talk2 : &comic_hood_talk2
        };
        for (int frame = 0; frame < 2; frame++) {
            ui_canvas a;
            ui_canvas b;
            ui_canvas_init(&a, actual);
            ui_canvas_init(&b, expected);
            comic_view v = {0};
            v.screen = COMIC_SPEAKING;
            v.gentleman = gentle;
            comic_view_draw(&a, &v, (uint64_t)(frame + 1) * 200);
            comic_background(&b, theme, 0, 480);
            comic_stripes(&b, theme, 345, 376);
            const comic_image *patch = patches[frame];
            int left = 55 + patch->x;
            int right = left + patch->w;
            int top = 164 + patch->y;
            int bottom = top + patch->h;
            int clips[4][4] = {{0, 320, 0, top}, {0, 320, bottom, 480},
                               {0, left, top, bottom}, {right, 320, top, bottom}};
            for (int i = 0; i < 4; i++) {
                b.clip_left = clips[i][0];
                b.clip_right = clips[i][1];
                b.clip_top = clips[i][2];
                b.clip_bottom = clips[i][3];
                comic_sprite(&b, 55, 164, rest, COMIC_NORMAL);
            }
            b.clip_left = 0;
            b.clip_right = 320;
            b.clip_top = 0;
            b.clip_bottom = 480;
            comic_sprite(&b, 55, 164, patch, COMIC_NORMAL);
            for (int y = 200; y < 376; y++) {
                assert(memcmp(actual + y * 320, expected + y * 320,
                              320 * sizeof(uint16_t)) == 0);
            }
        }
    }
}

static void night_brightness_test(void)
{
    static uint16_t pixels[320 * 480];
    ui_canvas canvas;
    ui_canvas_init(&canvas, pixels);
    comic_view view = {0};
    view.screen = COMIC_NIGHT;
    view.time = "12:34";
    comic_view_draw(&canvas, &view, 0);
    int bright = 0;
    for (size_t i = 0; i < 320 * 480; i++) {
        if (pixels[i] == 0xffff) {
            bright++;
        }
    }
    assert(bright > 100);
}

static void night_spacing_test(void)
{
    static uint16_t clock_pixels[320 * 480];
    static uint16_t date_pixels[320 * 480];
    ui_canvas clock_canvas;
    ui_canvas date_canvas;
    ui_canvas_init(&clock_canvas, clock_pixels);
    ui_canvas_init(&date_canvas, date_pixels);
    comic_view view = {0};
    view.screen = COMIC_NIGHT;
    view.time = "12:34";
    view.date = "";
    comic_view_draw(&clock_canvas, &view, 0);
    view.time = "";
    view.date = "Viernes, 25 de diciembre";
    comic_view_draw(&date_canvas, &view, 0);
    int clock_bottom = -1;
    int date_top = 480;
    for (int y = 0; y < 480; y++) {
        for (int x = 0; x < 320; x++) {
            if (clock_pixels[y * 320 + x]) {
                clock_bottom = y;
            }
            if (date_pixels[y * 320 + x] && date_top == 480) {
                date_top = y;
            }
        }
    }
    assert(clock_bottom >= 0 && date_top < 480);
    assert(date_top - clock_bottom - 1 >= 14);
}

static void idle_center_test(void)
{
    static uint16_t actual[320 * 480], expected[320 * 480];
    const char *times[] = {NULL, "12:34", "08:01", "23:59"};
    const char *dates[] = {NULL, "Hoy", "Viernes, 25 de diciembre", "Lunes, 1 de enero"};
    for (int theme = 0; theme < 2; theme++) {
        const comic_theme *t = theme ? &comic_theme_gentle : &comic_theme_hood;
        for (int i = 0; i < 4; i++) {
            ui_canvas a, b;
            ui_canvas_init(&a, actual); ui_canvas_init(&b, expected);
            comic_view v = {.screen = COMIC_IDLE, .gentleman = theme,
                            .time = times[i], .date = dates[i]};
            comic_view_draw(&a, &v, 0);
            const char *lines[] = {"NOVA · EN CASA", times[i] ? times[i] : "--:--",
                                   dates[i] ? dates[i] : ""};
            const comic_font *fonts[] = {&comic_font_label, &comic_font_clock, &comic_font_body};
            int clock_shift = 0;
            for (int line = 0; line < 3; line++) {
                if (!*lines[line]) continue;
                ui_rect(&b, 0, 0, 320, 100, t->paper);
                comic_text_center(&b, 15, 0, 290, fonts[line], lines[line], t->ink);
                int left = 320, right = -1;
                for (int y = 0; y < 100; y++) for (int x = 15; x < 305; x++) {
                    if (expected[y * 320 + x] != t->paper) {
                        if (x < left) left = x;
                        if (x > right) right = x;
                    }
                }
                assert(left < 320 && right >= 0);
                int delta = 319 - left - right;
                if (line == 1 && (delta > 2 || delta < -2))
                    clock_shift = delta >= 0 ? (delta + 1) / 2 : (delta - 1) / 2;
                if (line != 1) assert(delta >= -2 && delta <= 2);
                assert(delta - 2 * (line == 1 ? clock_shift : 0) >= -2 &&
                       delta - 2 * (line == 1 ? clock_shift : 0) <= 2);
            }
            comic_bubble(&b, t, 15, 56, 290, 128, 183, 0);
            comic_text_center(&b, 15, 71, 290, &comic_font_label, "NOVA · EN CASA", t->ink);
            comic_text_center(&b, 15 + clock_shift, 75, 290, &comic_font_clock,
                              times[i] ? times[i] : "--:--", t->ink);
            comic_text_center(&b, 15, 152, 290, &comic_font_body,
                              dates[i] ? dates[i] : "", t->ink);
            for (int y = 61; y < 179; y++) {
                if (memcmp(actual + y * 320 + 20, expected + y * 320 + 20,
                           280 * sizeof(uint16_t)) != 0) {
                    fprintf(stderr, "idle mismatch %d y %d shift %d\n", i, y, clock_shift);
                    assert(0);
                }
            }
        }
    }
}

static void away_label_test(void)
{
    static uint16_t home[320 * 480], away[320 * 480], reference[320 * 480];
    ui_canvas a, b, r;
    ui_canvas_init(&a, home); ui_canvas_init(&b, away); ui_canvas_init(&r, reference);
    for (int gentle = 0; gentle < 2; gentle++) {
        const comic_theme *t = gentle ? &comic_theme_gentle : &comic_theme_hood;
        for (int screen = COMIC_IDLE; screen <= COMIC_NIGHT; screen++) {
            for (int muted = 0; muted < 2; muted++) {
                comic_view v = {.screen = (comic_screen)screen, .gentleman = gentle,
                                .muted = muted, .time = "14:56", .date = "Hoy"};
                comic_view_draw(&a, &v, 0);
                v.away = 1;
                comic_view_draw(&b, &v, 0);
                if (screen != COMIC_IDLE) {
                    assert(memcmp(home, away, sizeof(home)) == 0);
                    continue;
                }
                memcpy(reference, home, sizeof(home));
                int y = muted ? 92 : 56;
                ui_rect(&r, 20, y + 9, 280, 20, t->paper);
                comic_text_center(&r, 15, y + 15, 290, &comic_font_label,
                                  "NOVA · FUERA DE CASA", t->ink);
                assert(memcmp(reference, away, sizeof(away)) == 0);
                assert(memcmp(home, away, sizeof(home)) != 0);
            }
        }
    }
}

static void footer_test(void)
{
    static uint16_t normal[320 * 480], silent[320 * 480];
    ui_canvas a, b;
    ui_canvas_init(&a, normal); ui_canvas_init(&b, silent);
    comic_view v = {.screen = COMIC_IDLE, .volume = 70};
    comic_view_draw(&a, &v, 0);
    v.volume = 0;
    comic_view_draw(&b, &v, 0);
    assert(comic_text_width(&comic_font_body, "100 %") <= 78);
    assert(comic_text_width(&comic_font_body, "Silenciar") <= 78);
    assert(comic_text_width(&comic_font_body, "Sonido") <= 78);
    assert(comic_text_width(&comic_font_body, "Micro") <= 78);
    const char *glyphs = "0123456789 %SilenciarSonidoMicro";
    for (const unsigned char *p = (const unsigned char *)glyphs; *p; p++) {
        int found = 0;
        for (unsigned i = 0; i < comic_font_body.count; i++)
            found |= comic_font_body.glyphs[i].codepoint == *p;
        assert(found);
    }
    int icon_changed = 0;
    for (int y = 443; y < 464; y++)
        for (int x = 108; x < 131; x++)
            icon_changed |= normal[y * 320 + x] != silent[y * 320 + x];
    assert(icon_changed);
    int changed = 0;
    for (int y = 432; y < 480; y++)
        for (int x = 107; x < 214; x++)
            changed |= normal[y * 320 + x] != silent[y * 320 + x];
    assert(changed);
    assert(memcmp(normal, silent, 432 * 320 * sizeof(uint16_t)) == 0);
}

int main(void)
{
    footer_test();
    away_label_test();
    idle_center_test();
    night_spacing_test();
    night_brightness_test();
    scroll_test();
    talking_composition_test();
    empty_defaults_test();
    pages_and_hits();
    animation_test();
    animation_guard_test();
    puts("comic view: PASS");
    return 0;
}
