#include "ui/wifi_portable.h"
#include "ui/idle_view.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static uint16_t pixels[320 * 480 + 2];
static uint16_t expected[320 * 480];

int main(void)
{
    wifi_credentials in = {0}, out = {0};
    uint8_t blob[WIFI_CREDENTIAL_BLOB_SIZE];
    memset(in.ssid, 'X', 32);
    in.ssid_len = 32;
    memset(in.password, 'p', 63);
    assert(wifi_credentials_encode(blob, sizeof blob, &in));
    assert(wifi_credentials_decode(&out, blob, sizeof blob));
    assert(!memcmp(&in, &out, sizeof in));
    assert(!wifi_credentials_decode(&out, blob, sizeof blob - 1));
    blob[0]++;
    assert(!wifi_credentials_decode(&out, blob, sizeof blob));
    blob[0]--;
    blob[1] = 33;
    assert(!wifi_credentials_decode(&out, blob, sizeof blob));
    blob[1] = 0;
    assert(!wifi_credentials_decode(&out, blob, sizeof blob));
    blob[1] = 32;
    blob[2] = 64;
    assert(!wifi_credentials_decode(&out, blob, sizeof blob));
    assert(wifi_auth_security(0) == WIFI_OPEN);
    assert(wifi_auth_security(3) == WIFI_SECURED);
    assert(wifi_auth_security(4) == WIFI_SECURED);
    assert(wifi_auth_security(6) == WIFI_SECURED);
    assert(wifi_auth_security(7) == WIFI_SECURED);
    assert(wifi_auth_security(1) == WIFI_UNSUPPORTED);
    assert(wifi_auth_security(2) == WIFI_UNSUPPORTED);
    assert(wifi_auth_security(5) == WIFI_UNSUPPORTED);
    assert(wifi_auth_security(9) == WIFI_UNSUPPORTED);
    assert(wifi_disconnect_error(202) == WIFI_BAD_PASSWORD);
    assert(wifi_disconnect_error(15) == WIFI_BAD_PASSWORD);
    assert(wifi_disconnect_error(204) == WIFI_BAD_PASSWORD);
    assert(wifi_disconnect_error(201) == WIFI_NOT_FOUND);
    assert(wifi_disconnect_error(210) == WIFI_NOT_FOUND);
    assert(wifi_disconnect_error(1) == WIFI_TIMEOUT);
    assert(wifi_disconnect_is_stale(8, 1));
    assert(!wifi_disconnect_is_stale(8, 0));
    assert(!wifi_disconnect_is_stale(202, 1));
    assert(!wifi_disconnect_is_stale(202, 0));
    wifi_setup s;
    wifi_action a;
    wifi_rect r;
    wifi_setup_init(&s);
    wifi_setup_start(&s);
    wifi_setup_scan_result(&s, NULL, 0);
    assert(!wifi_setup_button_rect(&s, WIFI_BUTTON_CLOSE, &r));
    wifi_setup_start_allow_close(&s, 1);
    wifi_setup_scan_result(&s, NULL, 0);
    assert(wifi_setup_button_rect(&s, WIFI_BUTTON_CLOSE, &r));
    wifi_setup_touch(&s, WIFI_DOWN, r.x + 1, r.y + 1, &a);
    wifi_setup_touch(&s, WIFI_UP, r.x + 1, r.y + 1, &a);
    assert(a.kind == WIFI_ACT_CLOSE);
    wifi_setup_start_allow_close(&s, 0);
    wifi_setup_scan_result(&s, NULL, 0);
    assert(!wifi_setup_button_rect(&s, WIFI_BUTTON_CLOSE, &r));
    ui_canvas c;
    pixels[0] = pixels[320 * 480 + 1] = 0x7357;
    ui_canvas_init(&c, pixels + 1);
    idle_view_draw(&c, NULL, 0);
    idle_view_draw(&c, in.ssid, in.ssid_len);
    const uint8_t cafe[] = "Cafetería";
    idle_view_draw(&c, cafe, sizeof cafe - 1);
    memcpy(expected, pixels + 1, sizeof expected);
    ui_rect(&c, 0, 0, 320, 480, 0x0842);
    ui_text_centered(&c, 12, 100, 296, 56, UI_FONT_24, "Cafetería", 0xffff);
    wifi_rect button = idle_view_button_rect();
    ui_round_rect(&c, button.x, button.y, button.w, button.h, 8, 0x2965);
    ui_text_centered(&c, button.x, button.y, button.w, button.h, UI_FONT_24,
                     "Cambiar wifi", 0xffff);
    assert(memcmp(expected, pixels + 1, sizeof expected) == 0);
    assert(pixels[0] == 0x7357 && pixels[320 * 480 + 1] == 0x7357);
    r = idle_view_button_rect();
    assert(r.x >= 0 && r.y >= 0 && r.x + r.w <= 320 && r.y + r.h <= 480);
    assert(idle_view_hit(r.x, r.y));
    assert(!idle_view_hit(r.x + r.w, r.y));
    puts("portable wifi and idle: PASS");
    return 0;
}
