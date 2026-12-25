#include "ui/comic_draw.h"
#include "ui/comic_view.h"
#include <assert.h>
#include <stdio.h>
#include <limits.h>
#include <string.h>

static void text_test(void)
{
    const comic_font *font = &comic_font_body;
    int a = comic_text_width(font, "a");
    int b = comic_text_width(font, "b");
    assert(a > 0);
    assert(comic_text_width(font, "ab") == a + b);
    assert(comic_text_width(font, "🦊") == comic_text_width(font, "?"));
    size_t start = 0;
    size_t end = 0;
    assert(comic_text_page(font, "uno dos tres", 30, 1, 0, &start, &end) > 1);
    assert(start == 0 && end > start);
}

static void lines_draw_test(void)
{
    static uint16_t old_pixels[320 * 480];
    static uint16_t new_pixels[320 * 480];
    ui_canvas old_canvas;
    ui_canvas new_canvas;
    ui_canvas_init(&old_canvas, old_pixels);
    ui_canvas_init(&new_canvas, new_pixels);
    const char *text = "Mañana volveré a casa con muchas cosas para toda la familia.";
    comic_text_page_draw(&old_canvas, 30, 80, 260, 3, &comic_font_body, text, 0, 0xffff);
    comic_text_lines_draw(&new_canvas, 30, 80, 260, 0, 3, &comic_font_body, text, 0xffff);
    assert(memcmp(old_pixels, new_pixels, sizeof(old_pixels)) == 0);
}

static void line_offsets_test(void)
{
    uint64_t offsets[16] = {0};
    int width = comic_text_width(&comic_font_body, "café ");
    assert(comic_text_lines(&comic_font_body, "", width, offsets, 16) == 0);
    assert(comic_text_lines(&comic_font_body, "café café café", width, offsets, 16) == 3);
    assert(offsets[0] == 0 && offsets[1] == 5 && offsets[2] == 10);
    int count = comic_text_lines(&comic_font_body, "aaaaaaaaaa", width, offsets, 16);
    assert(count > 1);
    assert(offsets[0] == 0 && offsets[1] > 0);
}

static void sprite_test(void)
{
    static uint16_t pixels[322 * 482];
    uint16_t colors[] = {0xf800, 0xf800, 0xf800};
    uint8_t alpha[] = {0, 128, 255};
    comic_image image = {3, 1, 0, 0, colors, alpha};
    ui_canvas c;
    for (size_t i = 0; i < sizeof(pixels) / sizeof(pixels[0]); i++) {
        pixels[i] = 0x1234;
    }
    ui_canvas_init_stride(&c, &pixels[323], 322);
    comic_sprite(&c, 0, 0, &image, COMIC_NORMAL);
    assert(pixels[323] == 0x1234);
    assert(pixels[325] == 0xf800);
    assert(pixels[324] == 0x890a);
    assert(c.dirty_start == 0 && c.dirty_count == 4);
    assert(pixels[322] == 0x1234 && pixels[643] == 0x1234);
}

static void rendered_text_test(void)
{
    static uint16_t first[320 * 480];
    static uint16_t second[320 * 480];
    ui_canvas a;
    ui_canvas b;
    ui_canvas_init(&a, first);
    ui_canvas_init(&b, second);
    comic_text(&a, 0, 0, 100, &comic_font_body, "🦊", 0xffff);
    comic_text(&b, 0, 0, 100, &comic_font_body, "?", 0xffff);
    assert(memcmp(first, second, sizeof(first)) == 0);
    memset(first, 0, sizeof(first));
    memset(second, 0, sizeof(second));
    assert(comic_text_box(&a, 0, 0, 70, 1, &comic_font_body,
                          "una frase muy larga", 0xffff) == 1);
    int ellipsis = comic_text_width(&comic_font_body, "…");
    comic_text(&b, 70 - ellipsis, 0, ellipsis, &comic_font_body, "…", 0xffff);
    int seen = 0;
    for (size_t i = 0; i < 320 * 480; i++) {
        if (second[i]) {
            assert(first[i] == second[i]);
            seen++;
        }
    }
    assert(seen > 0);
}

static void page_test(void)
{
    char text[1024] = "";
    for (int i = 0; i < 50; i++) {
        strcat(text, "mañana café ");
    }
    size_t previous = 0;
    int count = comic_text_page(&comic_font_body, text, 80, 3, 0, NULL, NULL);
    assert(count > 1);
    for (int page = 0; page < count; page++) {
        size_t start = 0;
        size_t end = 0;
        assert(comic_text_page(&comic_font_body, text, 80, 3, page, &start, &end) == count);
        assert(start == previous && end > start);
        assert(((unsigned char)text[end] & 0xc0) != 0x80);
        previous = end;
    }
    assert(previous == strlen(text));
}

static void clipping_test(void)
{
    static uint16_t pixels[322 * 482];
    ui_canvas c;
    for (size_t i = 0; i < sizeof(pixels) / sizeof(pixels[0]); i++) {
        pixels[i] = 0x1357;
    }
    ui_canvas_init_stride(&c, &pixels[323], 322);
    const int positions[] = {INT_MIN, -30, 0, 310, 470, INT_MAX};
    for (size_t i = 0; i < sizeof(positions) / sizeof(positions[0]); i++) {
        for (size_t j = 0; j < sizeof(positions) / sizeof(positions[0]); j++) {
            int x = positions[i];
            int y = positions[j];
            comic_text(&c, x, y, 60, &comic_font_body, "mañana", 0xffff);
            comic_text_center(&c, x, y, 60, &comic_font_body, "hola", 0xffff);
            comic_text_box(&c, x, y, 60, 2, &comic_font_body, "uno dos tres", 0xffff);
            comic_sprite(&c, x, y, &comic_hood_rest, COMIC_GREY);
            comic_icon_draw(&c, x, y, &comic_icon_gear, 0xffff);
            comic_bubble(&c, &comic_theme_hood, x, y, 40, 35, x, 1);
            comic_cloud(&c, &comic_theme_hood, x, y, 40, 35);
            comic_burst(&c, &comic_theme_hood, x, y, 40, 35);
            comic_button(&c, &comic_theme_hood, x, y, 40, 35, "ok", COMIC_BUTTON, 0);
            comic_meter(&c, 0xffff, x, y, 3);
            comic_arcs(&c, 0xffff, x, y, 0, 1);
            comic_sparkle(&c, 0xffff, x, y, 20);
        }
    }
    comic_background(&c, &comic_theme_hood, -100, 10);
    comic_stripes(&c, &comic_theme_hood, 470, INT_MAX);
    for (int y = 0; y < 482; y++) {
        assert(pixels[y * 322] == 0x1357);
        assert(pixels[y * 322 + 321] == 0x1357);
    }
    for (int x = 0; x < 322; x++) {
        assert(pixels[x] == 0x1357);
        assert(pixels[481 * 322 + x] == 0x1357);
    }
}

static void sparkle_test(void)
{
    static uint16_t pixels[320 * 480];
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    for (size_t i = 0; i < 320 * 480; i++) {
        pixels[i] = 0x1234;
    }
    comic_sparkle(&c, 0xffff, 40, 40, 10);
    assert(pixels[40 * 320 + 31] == 0xffff);
    assert(pixels[40 * 320 + 49] == 0xffff);
    assert(pixels[31 * 320 + 40] == 0xffff);
    assert(pixels[49 * 320 + 40] == 0xffff);
    assert(pixels[35 * 320 + 35] == 0x1234);
    assert(pixels[42 * 320 + 51] == 0);
}

static void background_clip_test(void)
{
    static uint16_t pixels[320 * 480];
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    for (size_t i = 0; i < 320 * 480; i++) {
        pixels[i] = 0x1234;
    }
    c.clip_top = 1;
    comic_background(&c, &comic_theme_hood, 0, 3);
    assert(pixels[320] == comic_theme_hood.panel);
    assert(pixels[0] == 0x1234);
    c.clip_top = 0;
    comic_background(&c, &comic_theme_hood, 12, 13);
    assert(pixels[12 * 320] == comic_theme_hood.dot);
    assert(pixels[13 * 320] == comic_theme_hood.dot);
    assert(pixels[13 * 320 + 2] == 0x1234);
}

static void stripe_test(void)
{
    static uint16_t pixels[320 * 480];
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    comic_stripes(&c, &comic_theme_hood, 345, 376);
    assert(pixels[345 * 320] == comic_theme_hood.ink);
    assert(pixels[375 * 320] == comic_theme_hood.ink);
}

static void view_test(void)
{
    static uint16_t pixels[322 * 482];
    ui_canvas c;
    for (int gentle = 0; gentle < 2; gentle++) {
        for (int screen = COMIC_IDLE; screen <= COMIC_NIGHT; screen++) {
            for (size_t i = 0; i < sizeof(pixels) / sizeof(pixels[0]); i++) {
                pixels[i] = 0x1357;
            }
            ui_canvas_init_stride(&c, &pixels[323], 322);
            comic_view v = {0};
            v.screen = (comic_screen)screen;
            v.gentleman = gentle;
            v.volume = 70;
            v.level = 3;
            comic_view_draw(&c, &v, 0);
            assert(c.dirty_count > 0);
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

int main(void)
{
    view_test();
    background_clip_test();
    stripe_test();
    sparkle_test();
    text_test();
    line_offsets_test();
    lines_draw_test();
    sprite_test();
    rendered_text_test();
    page_test();
    clipping_test();
    puts("comic draw: PASS");
    return 0;
}
