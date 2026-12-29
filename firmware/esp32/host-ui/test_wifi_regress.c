#include "ui/wifi_setup.h"
#include <stdio.h>
#include <string.h>

static int failures;

static void check(int condition, const char *name)
{
    if (!condition) {
        fprintf(stderr, "FAIL: %s\n", name);
        failures++;
    }
}

static wifi_action tap(wifi_setup *s, wifi_rect r)
{
    wifi_action a;
    wifi_setup_touch(s, WIFI_DOWN, r.x + 1, r.y + 1, &a);
    wifi_setup_touch(s, WIFI_UP, r.x + 1, r.y + 1, &a);
    return a;
}

static wifi_action button(wifi_setup *s, wifi_button b)
{
    wifi_rect r;
    if (!wifi_setup_button_rect(s, b, &r)) {
        failures++;
        return (wifi_action){0};
    }
    return tap(s, r);
}

static void test_visibility_reset(void)
{
    wifi_setup s;
    wifi_setup_init(&s);
    s.show_password = 1;
    wifi_setup_start(&s);
    check(!s.show_password, "visibility reset on start");
    s.screen = WIFI_PASSWORD;
    s.show_password = 1;
    button(&s, WIFI_BUTTON_CANCEL);
    check(!s.show_password, "visibility reset on cancel");
    s.screen = WIFI_LIST;
    s.show_password = 1;
    button(&s, WIFI_BUTTON_RESCAN);
    check(!s.show_password, "visibility reset on rescan");
    s.screen = WIFI_ERROR;
    s.show_password = 1;
    button(&s, WIFI_BUTTON_CHOOSE);
    check(!s.show_password, "visibility reset on choose another");
    s.screen = WIFI_CONNECTING;
    s.show_password = 1;
    wifi_setup_connected(&s);
    check(!s.show_password, "visibility reset on success");
    s.screen = WIFI_LIST;
    s.show_password = 1;
    s.count = 1;
    s.aps[0].ssid_len = 1;
    s.aps[0].security = WIFI_SECURED;
    wifi_rect row;
    wifi_setup_row_rect(&s, 0, &row);
    tap(&s, row);
    check(s.screen == WIFI_PASSWORD && !s.show_password, "visibility reset on network choice");
    s.screen = WIFI_ERROR;
    s.show_password = 1;
    button(&s, WIFI_BUTTON_RETRY);
    check(s.screen == WIFI_PASSWORD && s.show_password, "retry retains visibility");
}

static void test_hidden_short_password(void)
{
    wifi_setup s;
    wifi_setup_init(&s);
    s.screen = WIFI_PASSWORD;
    s.ssid[0] = 'x';
    s.ssid_len = 1;
    s.password[0] = 'a';
    s.password_len = 1;
    check(button(&s, WIFI_BUTTON_CONFIRM).kind == WIFI_ACT_NONE && s.screen == WIFI_PASSWORD,
          "hidden short password rejected");
}

static void test_control_drag(void)
{
    wifi_setup s;
    wifi_action a;
    wifi_rect r;
    wifi_setup_init(&s);
    s.screen = WIFI_PASSWORD;
    wifi_setup_button_rect(&s, WIFI_BUTTON_SHOW, &r);
    wifi_setup_touch(&s, WIFI_DOWN, r.x + 1, r.y + 1, &a);
    wifi_setup_touch(&s, WIFI_MOVE, r.x + 30, r.y + 20, &a);
    wifi_setup_touch(&s, WIFI_UP, r.x + 30, r.y + 20, &a);
    check(s.show_password, "button drag inside activates");
    s.screen = WIFI_NAME;
    wifi_key k;
    wifi_setup_key_at(&s, 0, &k);
    wifi_setup_touch(&s, WIFI_DOWN, k.rect.x + 1, k.rect.y + 1, &a);
    wifi_setup_touch(&s, WIFI_MOVE, k.rect.x + 25, k.rect.y + 30, &a);
    wifi_setup_touch(&s, WIFI_UP, k.rect.x + 25, k.rect.y + 30, &a);
    check(s.ssid_len == 1 && s.ssid[0] == 'q', "key drag inside activates");
}

static void test_qwerty(void)
{
    wifi_setup s;
    wifi_key k;
    wifi_setup_init(&s);
    s.screen = WIFI_NAME;
    check(wifi_setup_key_at(&s, 0, &k) && !strcmp(k.text, "q"), "QWERTY first key");
    check(wifi_setup_key_at(&s, 10, &k) && !strcmp(k.text, "a") && k.rect.x == 0,
          "Spanish QWERTY aligned second row");
    check(wifi_setup_key_at(&s, 20, &k) && k.kind == WIFI_KEY_SHIFT && k.rect.w == 32,
          "QWERTY shift position");
    tap(&s, k.rect);
    check(s.page == 1 && wifi_setup_key_at(&s, 0, &k) && !strcmp(k.text, "Q"),
          "shift uppercase");
    wifi_setup_key_at(&s, 29, &k);
    tap(&s, k.rect);
    check(s.page == 2 && wifi_setup_key_at(&s, 0, &k) && !strcmp(k.text, "1"), "symbol mode");
    wifi_setup_key_at(&s, 20, &k);
    tap(&s, k.rect);
    check(s.page == 3, "symbol shift");
    wifi_setup_key_at(&s, 29, &k);
    tap(&s, k.rect);
    check(s.page == 0, "abc returns lowercase");
    unsigned seen[127] = {0};
    for (unsigned page = 0; page < 6; page++) {
        s.page = page;
        for (size_t i = 0; i < wifi_setup_key_count(&s); i++) {
            if (wifi_setup_key_at(&s, i, &k) && k.kind == WIFI_KEY_CHAR) {
                if ((unsigned char)k.text[0] < 127) {
                    seen[(unsigned char)k.text[0]]++;
                }
                check(k.rect.h >= 44, "key height");
            }
        }
    }
    for (unsigned ch = 33; ch <= 126; ch++) {
        check(seen[ch] != 0, "printable key reachable");
    }
}

static void test_saved_rows(void)
{
    wifi_setup s;
    wifi_action a;
    wifi_rect row, forget;
    wifi_saved saved[8] = {0};
    wifi_ap scan[32] = {0};
    wifi_setup_init(&s);
    wifi_setup_start_allow_close(&s, 1);
    for (int i = 0; i < 8; i++) {
        saved[i].ssid[0] = (uint8_t)('a' + i);
        saved[i].ssid_len = 1;
        saved[i].secured = 1;
    }
    wifi_setup_set_saved(&s, saved, 8);
    for (int i = 0; i < 32; i++) {
        scan[i].ssid[0] = (uint8_t)(128 + i);
        scan[i].ssid_len = 1;
        scan[i].rssi = (int8_t)(-32 - i);
        scan[i].security = WIFI_OPEN;
    }
    scan[0].ssid[0] = 'a'; /* open twin */
    wifi_setup_scan_result(&s, scan, 32);
    check(s.count == 40 && !s.aps[0].saved && s.aps[0].in_range,
          "32 visible and eight saved, open twin not saved");
    check(s.aps[32].saved && !s.aps[32].in_range && s.aps[32].ssid[0] == 'a',
          "saved twin is out of range");
    wifi_setup_row_rect(&s, 0, &row);
    a = tap(&s, row);
    check(a.kind == WIFI_ACT_NONE && s.screen == WIFI_LIST, "open twin is inert");
    s.scroll = 32 * 56;
    check(wifi_setup_row_rect(&s, 32, &row) &&
          wifi_setup_row_forget_rect(&s, 32, &forget) && forget.w >= 72 && forget.h >= 44 &&
          forget.x >= row.x && forget.x + forget.w <= row.x + row.w,
          "forget target bounds");
    wifi_setup_touch(&s, WIFI_DOWN, forget.x, forget.y, &a);
    check(wifi_setup_row_forget_pressed(&s, 32), "forget pressed feedback");
    wifi_setup_touch(&s, WIFI_UP, forget.x, forget.y, &a);
    check(s.screen == WIFI_FORGET && a.kind == WIFI_ACT_NONE, "forget border opens confirmation");
    int scroll = s.scroll;
    button(&s, WIFI_BUTTON_CANCEL);
    check(s.screen == WIFI_LIST && s.scroll == scroll, "cancel keeps scroll");
    wifi_setup_touch(&s, WIFI_DOWN, forget.x, forget.y, &a);
    wifi_setup_touch(&s, WIFI_MOVE, forget.x, forget.y - 30, &a);
    wifi_setup_touch(&s, WIFI_UP, forget.x, forget.y - 30, &a);
    check(s.screen == WIFI_LIST && s.scroll > scroll && a.kind == WIFI_ACT_NONE, "forget drag scrolls");
    s.scroll = 32 * 56;
    wifi_setup_touch(&s, WIFI_DOWN, 30, 70, &a);
    wifi_setup_touch(&s, WIFI_MOVE, 30, 40, &a);
    wifi_setup_touch(&s, WIFI_UP, 30, 40, &a);
    check(s.screen == WIFI_LIST && s.scroll > 32 * 56 && a.kind == WIFI_ACT_NONE,
          "row drag scrolls without activation");
    s.scroll = 32 * 56;
    memcpy(s.password, "oldsecret", 10);
    s.password_len = 9;
    wifi_setup_touch(&s, WIFI_DOWN, forget.x - 1, forget.y, &a);
    wifi_setup_touch(&s, WIFI_UP, forget.x - 1, forget.y, &a);
    check(a.kind == WIFI_ACT_CONNECT_SAVED && a.ssid[0] == 'a' && !a.password[0],
          "row border connects saved");
    int wiped = !s.password_len;
    for (size_t i = 0; i < sizeof s.password; i++) wiped &= s.password[i] == 0;
    check(wiped, "saved connection wipes password");
    wifi_setup_failed(&s, WIFI_TIMEOUT);
    a = button(&s, WIFI_BUTTON_RETRY);
    check(a.kind == WIFI_ACT_CONNECT_SAVED && !a.password[0], "saved retry repeats");
    wifi_setup_failed(&s, WIFI_BAD_PASSWORD);
    memcpy(s.password, "oldsecret", 10);
    s.password_len = 9;
    button(&s, WIFI_BUTTON_RETRY);
    wiped = s.screen == WIFI_PASSWORD && !s.password_len;
    for (size_t i = 0; i < sizeof s.password; i++) wiped &= s.password[i] == 0;
    check(wiped, "saved bad password asks empty");
    wifi_setup_wipe(&s);
    wifi_setup_init(&s);
    wifi_setup_start_allow_close(&s, 1);
    wifi_setup_set_saved(&s, saved, 1);
    wifi_setup_scan_result(&s, NULL, 0);
    wifi_setup_row_forget_rect(&s, 0, &forget);
    tap(&s, forget);
    a = button(&s, WIFI_BUTTON_FORGET);
    check(a.kind == WIFI_ACT_FORGET && a.ssid[0] == 'a' && !a.password[0] &&
          s.screen == WIFI_FORGET, "forget waits for persistence");
    wifi_setup_forget_failed(&s);
    check(s.screen == WIFI_FORGET_FAILED, "forget failure shown");
    button(&s, WIFI_BUTTON_CONTINUE);
    check(s.screen == WIFI_LIST && s.count == 1, "forget failure retains row");
    wifi_setup_row_forget_rect(&s, 0, &forget);
    tap(&s, forget);
    button(&s, WIFI_BUTTON_FORGET);
    wifi_setup_set_saved(&s, NULL, 0);
    check(s.screen == WIFI_LIST && !s.count && s.allow_close, "forget leaves close decision to caller");
    wifi_setup_set_allow_close(&s, 0);
    check(!s.allow_close, "caller can disable close offline");
    wifi_setup_set_allow_close(&s, 1);
    check(s.allow_close, "caller can retain close online");
    wifi_setup_start(&s);
    wifi_saved long_name = {.ssid_len = 32, .secured = 1};
    memset(long_name.ssid, 'L', 32);
    long_name.ssid[30] = 0xc3; long_name.ssid[31] = 0xb1;
    wifi_setup_set_saved(&s, &long_name, 1);
    wifi_setup_scan_result(&s, NULL, 0);
    wifi_setup_row_rect(&s, 0, &row);
    a = tap(&s, row);
    check(a.kind == WIFI_ACT_CONNECT_SAVED && a.ssid_len == 32 &&
          !memcmp(a.ssid, long_name.ssid, 32), "long UTF-8 name retained");
    wifi_setup_start(&s);
    wifi_saved utf = {.ssid = {0xc3, 0xb1}, .ssid_len = 2, .secured = 0};
    wifi_setup_set_saved(&s, &utf, 1);
    wifi_ap visible = {.ssid = {0xc3, 0xb1}, .ssid_len = 2, .security = WIFI_OPEN};
    wifi_setup_scan_result(&s, &visible, 1);
    check(s.count == 1 && s.aps[0].saved && s.aps[0].in_range, "visible open saved UTF-8");
    wifi_setup_row_rect(&s, 0, &row);
    a = tap(&s, row);
    check(a.kind == WIFI_ACT_CONNECT_SAVED && a.ssid_len == 2 &&
          !memcmp(a.ssid, "ñ", 2) && !a.password[0], "visible saved connects");
    wifi_setup_wipe(&s);
    check(!s.password_len && !s.password[0], "state wipe clears password");
    s.screen = WIFI_CONNECTING;
    s.automatic = 1;
    a = button(&s, WIFI_BUTTON_OTHER_NETWORK);
    check(a.kind == WIFI_ACT_OPEN_SETUP, "automatic choose setup");
    s.automatic = 0;
    check(!wifi_setup_button_rect(&s, WIFI_BUTTON_OTHER_NETWORK, &row), "manual attempt has no button");
}

static void test_forget_scroll_clamp(void)
{
    wifi_setup s;
    wifi_saved saved[8] = {0};
    wifi_rect r;
    wifi_setup_init(&s);
    wifi_setup_start(&s);
    for (int i = 0; i < 8; i++) {
        saved[i].ssid[0] = (uint8_t)('a' + i);
        saved[i].ssid_len = 1;
    }
    wifi_setup_set_saved(&s, saved, 8);
    wifi_setup_scan_result(&s, NULL, 0);
    s.scroll = wifi_setup_scroll_max(&s);
    check(wifi_setup_row_forget_rect(&s, 7, &r), "scrolled forget target");
    tap(&s, r);
    button(&s, WIFI_BUTTON_FORGET);
    wifi_setup_set_saved(&s, saved, 7);
    check(s.screen == WIFI_LIST && s.scroll == wifi_setup_scroll_max(&s) && s.scroll > 0,
          "forget clamps scroll without resetting it");
}

int main(void)
{
    test_forget_scroll_clamp();
    test_saved_rows();
    test_visibility_reset();
    test_hidden_short_password();
    test_control_drag();
    test_qwerty();
    if (failures) return 1;
    puts("wifi regressions: PASS");
    return 0;
}
