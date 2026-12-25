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

int main(void)
{
    test_visibility_reset();
    test_hidden_short_password();
    test_control_drag();
    test_qwerty();
    if (failures) return 1;
    puts("wifi regressions: PASS");
    return 0;
}
