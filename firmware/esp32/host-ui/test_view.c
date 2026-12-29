#include "ui/wifi_view.h"
#include "ui/comic_draw.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

#define W 320
#define H 480
static uint16_t guarded[W * H + 1024];
static uint16_t first[W * H];
static uint16_t second[W * H];
static uint16_t strided[(W + 7) * H + 2];

static void draw_guarded(const wifi_setup *s, unsigned tick)
{
    wifi_setup before = *s;
    ui_canvas c;
    for (size_t i = 0; i < sizeof guarded / sizeof guarded[0]; i++) guarded[i] = 0x7357;
    ui_canvas_init(&c, guarded + 512);
    wifi_view_draw(&c, s, tick);
    assert(!memcmp(&before, s, sizeof before));
    for (int i = 0; i < 512; i++) {
        assert(guarded[i] == 0x7357);
        assert(guarded[512 + W * H + i] == 0x7357);
    }
}

static void draw_copy(const wifi_setup *s, uint16_t *pixels)
{
    draw_guarded(s, 0);
    memcpy(pixels, guarded + 512, sizeof first);
}

static void test_stride(const wifi_setup *s)
{
    ui_canvas c;
    for (size_t i = 0; i < sizeof strided / sizeof strided[0]; i++) strided[i] = 0x7357;
    ui_canvas_init_stride(&c, strided + 1, W + 7);
    wifi_view_draw(&c, s, 0);
    assert(strided[0] == 0x7357 && strided[(W + 7) * H + 1] == 0x7357);
    for (int y = 0; y < H; y++) {
        for (int x = W; x < W + 7; x++) assert(strided[1 + y * (W + 7) + x] == 0x7357);
    }
}

static void test_screens_and_names(void)
{
    wifi_setup s;
    wifi_setup_init(&s);
    memset(s.ssid, 'W', sizeof s.ssid);
    s.ssid_len = 32;
    for (int screen = WIFI_SEARCHING; screen <= WIFI_ERROR; screen++) {
        s.screen = (wifi_screen)screen;
        for (int error = WIFI_BAD_PASSWORD; error <= WIFI_TIMEOUT; error++) {
            s.error = (wifi_error)error;
            draw_guarded(&s, (unsigned)error);
            test_stride(&s);
        }
    }
    memset(s.ssid, 0xff, sizeof s.ssid);
    s.screen = WIFI_PASSWORD;
    draw_copy(&s, first);
    memset(s.ssid, '?', sizeof s.ssid);
    draw_copy(&s, second);
    assert(!memcmp(first, second, sizeof first));
    memset(s.ssid, 0xff, sizeof s.ssid);
    s.screen = WIFI_LIST;
    s.count = 1;
    memcpy(s.aps[0].ssid, s.ssid, sizeof s.ssid);
    s.aps[0].ssid_len = 32;
    draw_guarded(&s, 0);
}

static void test_list_clipping(void)
{
    wifi_setup s;
    wifi_rect header, footer;
    wifi_setup_init(&s);
    s.screen = WIFI_LIST;
    s.count = 8;
    for (int i = 0; i < 8; i++) {
        memset(s.aps[i].ssid, 'W', 32);
        s.aps[i].ssid_len = 32;
        s.aps[i].security = WIFI_SECURED;
        s.aps[i].rssi = -50;
    }
    wifi_setup_area_rect(&s, WIFI_AREA_HEADER, &header);
    wifi_setup_button_rect(&s, WIFI_BUTTON_RESCAN, &footer);
    draw_copy(&s, first);
    for (int offset = 0; offset <= wifi_setup_scroll_max(&s); offset++) {
        s.scroll = offset;
        draw_copy(&s, second);
        for (int y = header.y; y < header.y + header.h; y++) {
            assert(!memcmp(first + y * W, second + y * W, W * sizeof(uint16_t)));
        }
        for (int y = footer.y; y < footer.y + footer.h; y++) {
            assert(!memcmp(first + y * W, second + y * W, W * sizeof(uint16_t)));
        }
    }
}

static void test_hidden_password(void)
{
    wifi_setup s;
    wifi_setup_init(&s);
    s.screen = WIFI_PASSWORD;
    memcpy(s.password, "password", 9);
    s.password_len = 8;
    draw_copy(&s, first);
    memcpy(s.password, "different", 9);
    s.password[8] = 0;
    draw_copy(&s, second);
    assert(!memcmp(first, second, sizeof first));
    s.show_password = 1;
    draw_copy(&s, second);
    assert(memcmp(first, second, sizeof first));
    memcpy(s.password, "password", 9);
    draw_copy(&s, first);
    assert(memcmp(first, second, sizeof first));
}

static void test_multibyte_password_rendering(void)
{
    wifi_setup s;
    wifi_setup_init(&s);
    s.screen = WIFI_PASSWORD;
    memcpy(s.password, "ñáx", sizeof "ñáx");
    s.password_len = 5;
    draw_copy(&s, first);
    memcpy(s.password, "abc", sizeof "abc");
    s.password_len = 3;
    draw_copy(&s, second);
    assert(!memcmp(first, second, sizeof first));
    s.show_password = 1;
    memcpy(s.password, "ñabcdefghijklmnopqr", sizeof "ñabcdefghijklmnopqr");
    s.password_len = (uint8_t)strlen(s.password);
    draw_copy(&s, first);
    memcpy(s.password, "abcdefghijklmnopqr", sizeof "abcdefghijklmnopqr");
    s.password_len = (uint8_t)strlen(s.password);
    draw_copy(&s, second);
    assert(!memcmp(first, second, sizeof first));
}

static void test_key_pressed_rectangle(void)
{
    wifi_setup s;
    wifi_action a;
    wifi_key k;
    wifi_setup_init(&s);
    s.screen = WIFI_NAME;
    for (unsigned page = 0; page < 4; page++) {
        s.page = page;
        draw_copy(&s, first);
        for (size_t i = 0; i < wifi_setup_key_count(&s); i++) {
            if (!wifi_setup_key_at(&s, i, &k)) continue;
            wifi_setup_touch(&s, WIFI_DOWN, k.rect.x + 2, k.rect.y + 2, &a);
            draw_copy(&s, second);
            int changed = 0;
            for (int y = 0; y < H; y++) {
                for (int x = 0; x < W; x++) {
                    if (first[y * W + x] == second[y * W + x]) continue;
                    assert(x >= k.rect.x && x < k.rect.x + k.rect.w);
                    assert(y >= k.rect.y && y < k.rect.y + k.rect.h);
                    changed++;
                }
            }
            assert(changed);
            s.down = 0;
        }
    }
}

static void glyphs(const comic_font *font, const char *text)
{
    const unsigned char *p = (const unsigned char *)text;
    while (*p) {
        unsigned cp = *p++;
        if (cp >= 0xc0) { cp = ((cp & 31) << 6) | (*p++ & 63); }
        int found = 0;
        for (unsigned i = 0; i < font->count; i++) found |= font->glyphs[i].codepoint == cp;
        assert(found);
    }
}

static void test_saved_views(void)
{
    wifi_setup s;
    wifi_action a;
    wifi_rect r;
    wifi_setup_init(&s);
    glyphs(&comic_font_title, "Olvidar red¿Olvidar esta red?No se ha podido olvidar la red");
    glyphs(&comic_font_label, "GuardadaFuera de alcance");
    glyphs(&comic_font_key, "OlvidarCancelarContinuarElegir otra red");
    s.screen = WIFI_LIST;
    s.count = 1;
    memset(s.aps[0].ssid, 'W', 32);
    s.aps[0].ssid_len = 32;
    s.aps[0].security = WIFI_SECURED;
    s.aps[0].saved = 1;
    s.aps[0].in_range = 1;
    draw_copy(&s, first);
    assert(wifi_setup_row_forget_rect(&s, 0, &r));
    wifi_setup_touch(&s, WIFI_DOWN, r.x + 2, r.y + 2, &a);
    draw_copy(&s, second);
    int changes = 0;
    for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) {
        if (first[y * W + x] != second[y * W + x]) {
            assert(x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h);
            changes++;
        }
    }
    assert(changes);
    s.down = 0;
    s.aps[0].in_range = 0;
    draw_copy(&s, second);
    assert(memcmp(first, second, sizeof first));
    s.screen = WIFI_FORGET;
    draw_copy(&s, first);
    s.screen = WIFI_FORGET_FAILED;
    draw_copy(&s, second);
    assert(memcmp(first, second, sizeof first));
    s.screen = WIFI_CONNECTING;
    s.automatic = 0;
    draw_copy(&s, first);
    s.automatic = 1;
    draw_copy(&s, second);
    assert(memcmp(first, second, sizeof first));
}

int main(void)
{
    test_saved_views();
    test_screens_and_names();
    test_list_clipping();
    test_hidden_password();
    test_multibyte_password_rendering();
    test_key_pressed_rectangle();
    puts("wifi view: PASS");
    return 0;
}
