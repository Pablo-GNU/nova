#include "ui/wifi_setup.h"
#include "ui/wifi_view.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

static wifi_action tap(wifi_setup *s, wifi_rect r)
{
    wifi_action a;
    int x = r.x + r.w / 2;
    int y = r.y + r.h / 2;
    wifi_setup_touch(s, WIFI_DOWN, x, y, &a);
    wifi_setup_touch(s, WIFI_UP, x, y, &a);
    return a;
}

static wifi_action button(wifi_setup *s, wifi_button b)
{
    wifi_rect r;
    assert(wifi_setup_button_rect(s, b, &r));
    return tap(s, r);
}

static void key_index(wifi_setup *s, size_t i)
{
    wifi_key k;
    assert(wifi_setup_key_at(s, i, &k));
    tap(s, k.rect);
}

static void set_page(wifi_setup *s, unsigned page)
{
    if ((s->page < 2) != (page < 2)) key_index(s, 28);
    if (s->page != page) key_index(s, 19);
    assert(s->page == page);
}

static void key(wifi_setup *s, char ch)
{
    wifi_key k;
    for (unsigned p = 0; p < 4; p++) {
        set_page(s, p);
        for (size_t i = 0; i < wifi_setup_key_count(s); i++) {
            if (wifi_setup_key_at(s, i, &k) &&
                ((k.kind == WIFI_KEY_CHAR && k.character == ch) ||
                 (k.kind == WIFI_KEY_SPACE && ch == ' '))) {
                tap(s, k.rect);
                return;
            }
        }
    }
    assert(0);
}

static int contains(const void *hay, size_t n, const char *needle)
{
    size_t m = strlen(needle);
    const unsigned char *p = hay;
    for (size_t i = 0; i + m <= n; i++) {
        if (!memcmp(p + i, needle, m)) return 1;
    }
    return 0;
}

static void test_sort_and_merge(void)
{
    wifi_setup s;
    wifi_ap a[4] = {
        {{'a'}, 1, -40, WIFI_OPEN}, {{'a'}, 1, -20, WIFI_SECURED},
        {{'a'}, 1, -60, WIFI_SECURED}, {{0}, 0, -1, WIFI_OPEN}
    };
    wifi_setup_init(&s);
    assert(wifi_setup_start(&s).kind == WIFI_ACT_SCAN);
    wifi_setup_scan_result(&s, a, 4);
    assert(s.count == 2 && s.aps[0].security == WIFI_SECURED);
    assert(s.aps[0].rssi == -20 && s.aps[1].security == WIFI_OPEN);
}

static void test_scanning_and_scrolling(void)
{
    wifi_setup s;
    wifi_action a;
    wifi_rect r;
    wifi_ap ap[40] = {0};
    wifi_setup_init(&s);
    wifi_setup_start(&s);
    for (int i = 0; i < 40; i++) {
        ap[i].ssid[0] = (unsigned char)(i + 128);
        ap[i].ssid_len = 1;
        ap[i].rssi = (int8_t)(i - 80);
        ap[i].security = WIFI_OPEN;
    }
    wifi_setup_scan_result(&s, ap, 32);
    assert(s.count == 32 && s.aps[0].ssid[0] == 159);
    wifi_setup_scan_result(&s, ap, 40);
    assert(s.count == 32 && s.aps[0].ssid[0] == 167 && s.aps[31].ssid[0] == 136);
    wifi_setup_touch(&s, WIFI_DOWN, 10, 70, &a);
    wifi_setup_scan_result(&s, ap, 32);
    wifi_setup_touch(&s, WIFI_UP, 10, 70, &a);
    assert(a.kind == WIFI_ACT_NONE && s.screen == WIFI_LIST);
    wifi_setup_touch(&s, WIFI_DOWN, 10, 300, &a);
    wifi_setup_touch(&s, WIFI_MOVE, 10, 60, &a);
    wifi_setup_touch(&s, WIFI_UP, 10, 60, &a);
    assert(s.scroll > 0 && s.screen == WIFI_LIST);
    int row = (100 - 56 + s.scroll) / 56;
    unsigned char expected = s.aps[row].ssid[0];
    wifi_setup_touch(&s, WIFI_DOWN, 10, 100, &a);
    wifi_setup_touch(&s, WIFI_UP, 10, 100, &a);
    assert(a.kind == WIFI_ACT_CONNECT && a.ssid[0] == expected && !a.password[0]);
    wifi_setup_scan_result(&s, ap, 1);
    assert(s.screen == WIFI_CONNECTING);
    wifi_setup_failed(&s, WIFI_TIMEOUT);
    assert(button(&s, WIFI_BUTTON_CHOOSE).kind == WIFI_ACT_SCAN);
    wifi_setup_connected(&s);
    wifi_setup_failed(&s, WIFI_TIMEOUT);
    assert(s.screen == WIFI_SEARCHING);
    wifi_setup_scan_failed(&s);
    assert(s.screen == WIFI_LIST);
    assert(wifi_setup_button_rect(&s, WIFI_BUTTON_OTHER, &r));
}

static void test_keyboard_and_limits(void)
{
    wifi_setup s;
    wifi_action a;
    wifi_key k;
    wifi_setup_init(&s);
    wifi_setup_start(&s);
    wifi_setup_scan_result(&s, NULL, 0);
    button(&s, WIFI_BUTTON_OTHER);
    assert(!wifi_setup_can_confirm(&s));
    for (int c = 32; c <= 126; c++) key(&s, (char)c);
    assert(s.ssid_len == 32 && wifi_setup_can_confirm(&s));
    button(&s, WIFI_BUTTON_CONFIRM);
    assert(s.screen == WIFI_PASSWORD && wifi_setup_can_confirm(&s));
    for (int c = 32; c <= 126; c++) {
        key(&s, (char)c);
        assert(s.password_len == 1 && s.password[0] == c);
        key_index(&s, 27);
    }
    key(&s, 'a');
    assert(!wifi_setup_can_confirm(&s));
    assert(button(&s, WIFI_BUTTON_CONFIRM).kind == WIFI_ACT_NONE);
    for (int i = 1; i < 7; i++) key(&s, 'a');
    assert(!wifi_setup_can_confirm(&s));
    key(&s, 'a');
    assert(wifi_setup_can_confirm(&s));
    for (int i = 8; i < 64; i++) key(&s, 'a');
    assert(s.password_len == 63);
    assert(wifi_setup_key_at(&s, 0, &k));
    wifi_setup_touch(&s, WIFI_DOWN, k.rect.x + 1, k.rect.y + 1, &a);
    wifi_setup_touch(&s, WIFI_UP, 319, 479, &a);
    assert(s.password_len == 63);
    a = button(&s, WIFI_BUTTON_CONFIRM);
    assert(a.kind == WIFI_ACT_CONNECT && strlen(a.password) == 63);
    wifi_setup_connected(&s);
    assert(!contains(&s, sizeof s, "aaaaaaaa"));
}

static void test_network_choices_and_cancel(void)
{
    wifi_setup s;
    wifi_rect r;
    wifi_action a;
    wifi_ap ap = {{0xff, 'x'}, 2, -20, WIFI_UNSUPPORTED};
    wifi_setup_init(&s);
    wifi_setup_scan_result(&s, &ap, 1);
    wifi_setup_row_rect(&s, 0, &r);
    tap(&s, r);
    assert(s.screen == WIFI_LIST);
    ap.security = WIFI_SECURED;
    wifi_setup_scan_result(&s, &ap, 1);
    tap(&s, r);
    assert(s.screen == WIFI_PASSWORD && !wifi_setup_can_confirm(&s));
    for (int i = 0; i < 7; i++) key(&s, 'z');
    assert(!wifi_setup_can_confirm(&s));
    assert(button(&s, WIFI_BUTTON_CONFIRM).kind == WIFI_ACT_NONE);
    key(&s, 'z');
    a = button(&s, WIFI_BUTTON_CONFIRM);
    assert(a.kind == WIFI_ACT_CONNECT && a.ssid_len == 2 && a.ssid[0] == 0xff);
    wifi_setup_failed(&s, WIFI_BAD_PASSWORD);
    button(&s, WIFI_BUTTON_RETRY);
    assert(s.password_len == 8);
    button(&s, WIFI_BUTTON_CANCEL);
    assert(!contains(&s, sizeof s, "zzzzzzzz"));
    ap.security = WIFI_OPEN;
    wifi_setup_scan_result(&s, &ap, 1);
    wifi_setup_row_rect(&s, 0, &r);
    a = tap(&s, r);
    assert(a.kind == WIFI_ACT_CONNECT && a.ssid[0] == 0xff && !a.password[0]);
    wifi_setup_connected(&s);
    assert(button(&s, WIFI_BUTTON_CONTINUE).kind == WIFI_ACT_CLOSE);
}

static void test_error_and_wiping(void)
{
    wifi_setup s;
    wifi_action a;
    wifi_rect r;
    wifi_ap ap = {{'x'}, 1, -20, WIFI_SECURED};
    wifi_setup_init(&s);
    wifi_setup_start(&s);
    for (int e = 0; e < 4; e++) {
        wifi_setup_scan_result(&s, &ap, 1);
        assert(wifi_setup_row_rect(&s, 0, &r));
        tap(&s, r);
        for (int j = 0; j < 8; j++) key(&s, 'z');
        a = button(&s, WIFI_BUTTON_CONFIRM);
        assert(a.kind == WIFI_ACT_CONNECT);
        wifi_setup_failed(&s, (wifi_error)e);
        assert(s.screen == WIFI_ERROR && s.error == (wifi_error)e);
        button(&s, WIFI_BUTTON_RETRY);
        assert(s.screen == WIFI_PASSWORD && s.password_len == 8);
        button(&s, WIFI_BUTTON_CONFIRM);
        wifi_setup_failed(&s, (wifi_error)e);
        assert(button(&s, WIFI_BUTTON_CHOOSE).kind == WIFI_ACT_SCAN);
        assert(!contains(&s, sizeof s, "zzzzzzzz"));
    }
    wifi_setup_wipe(&s);
    assert(!contains(&s, sizeof s, "zzzzzzzz"));
}

static void test_random_events(void)
{
    static uint16_t pixels[320 * 480];
    wifi_setup s;
    wifi_action a;
    wifi_ap ap[40] = {0};
    unsigned v = 1;
    ui_canvas c;
    wifi_setup_init(&s);
    for (int i = 0; i < 40; i++) {
        ap[i].ssid[0] = (uint8_t)(i + 1);
        ap[i].ssid_len = 1;
    }
    ui_canvas_init(&c, pixels);
    for (int i = 0; i < 200000; i++) {
        v = v * 1664525u + 1013904223u;
        int x = (int)(v % 500) - 90;
        v = v * 1664525u + 1013904223u;
        int y = (int)(v % 660) - 90;
        wifi_setup_touch(&s, (wifi_touch_phase)(v % 3), x, y, &a);
        if ((v & 1023) == 0) wifi_setup_scan_result(&s, ap, 40);
        if ((v & 2047) == 0) wifi_setup_failed(&s, WIFI_TIMEOUT);
        if (i % 500 == 0) wifi_view_draw(&c, &s, (unsigned)i);
        assert(s.screen >= WIFI_SEARCHING && s.screen <= WIFI_ERROR);
        assert(s.count <= 32 && s.ssid_len <= 32 && s.password_len <= 63);
        assert(s.scroll >= 0 && s.scroll <= wifi_setup_scroll_max(&s));
    }
}

int main(void)
{
    test_sort_and_merge();
    test_scanning_and_scrolling();
    test_keyboard_and_limits();
    test_network_choices_and_cancel();
    test_error_and_wiping();
    test_random_events();
    puts("wifi setup: PASS");
    return 0;
}
