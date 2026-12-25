#include "ui/wifi_view.h"

#include <stdio.h>
#include <string.h>

static uint16_t pixels[320 * 480];
static int gentleman;

static int frame(const wifi_setup *s)
{
    ui_canvas c;
    ui_canvas_init(&c, pixels);
    wifi_view_draw_themed(&c, s, 0, gentleman);
    for (size_t i = 0; i < 320 * 480; i++) {
        unsigned v = pixels[i];
        unsigned char rgb[3] = {
            (unsigned char)(((v >> 11) & 31) * 255 / 31),
            (unsigned char)(((v >> 5) & 63) * 255 / 63),
            (unsigned char)((v & 31) * 255 / 31)
        };
        if (fwrite(rgb, 1, 3, stdout) != 3) return 0;
    }
    return 1;
}

static void name(wifi_setup *s, const char *text)
{
    s->ssid_len = (uint8_t)strlen(text);
    memcpy(s->ssid, text, s->ssid_len);
}

int main(int argc, char **argv)
{
    static const char *const names[] = {
        "Casa", "Taller", "Vecinos 2", "Oficina", "Invitados",
        "Una red con un nombre muy largo", "Patio", "Cafetería"
    };
    wifi_setup s;
    wifi_setup_init(&s);
    if (argc == 2 && !strcmp(argv[1], "gentle")) {
        gentleman = 1;
        s.screen = WIFI_LIST;
        s.count = 1;
        memcpy(s.aps[0].ssid, "Casa", 4);
        s.aps[0].ssid_len = 4;
        s.aps[0].rssi = -50;
        s.aps[0].security = WIFI_SECURED;
        if (!frame(&s)) {
            return 1;
        }
        s.screen = WIFI_PASSWORD;
        name(&s, "Casa");
        if (!frame(&s)) {
            return 1;
        }
        s.screen = WIFI_ERROR;
        return frame(&s) ? 0 : 1;
    }
    if (argc == 2 && !strcmp(argv[1], "keyboard")) {
        s.screen = WIFI_PASSWORD;
        name(&s, "Casa");
        s.secured = 1;
        memcpy(s.password, "claveSegura", 12);
        s.password_len = 11;
        for (unsigned page = 0; page < 6; page++) {
            s.page = page;
            if (!frame(&s)) {
                return 1;
            }
        }
        s.page = 1;
        s.caps_lock = 1;
        s.letter_page = 1;
        return frame(&s) ? 0 : 1;
    }
    if (!frame(&s)) return 1;
    s.screen = WIFI_LIST;
    s.count = 8;
    for (size_t i = 0; i < s.count; i++) {
        s.aps[i].ssid_len = (uint8_t)strlen(names[i]);
        memcpy(s.aps[i].ssid, names[i], s.aps[i].ssid_len);
        s.aps[i].rssi = (int8_t)(-35 - (int)i * 7);
        s.aps[i].security = i == 3 ? WIFI_UNSUPPORTED : i == 4 ? WIFI_OPEN : WIFI_SECURED;
    }
    if (!frame(&s)) return 1;
    s.scroll = wifi_setup_scroll_max(&s) / 2;
    if (!frame(&s)) return 1;
    s.count = 0;
    s.scroll = 0;
    if (!frame(&s)) return 1;
    s.screen = WIFI_NAME;
    name(&s, "Casa");
    if (!frame(&s)) return 1;
    s.screen = WIFI_PASSWORD;
    s.secured = 1;
    memcpy(s.password, "claveSegura", 12);
    s.password_len = 11;
    s.page = 1;
    if (!frame(&s)) return 1;
    s.show_password = 1;
    s.page = 2;
    if (!frame(&s)) return 1;
    s.password_len = 4;
    s.password[4] = 0;
    s.show_password = 0;
    s.page = 0;
    name(&s, "Una red de nombre muy largo 123");
    if (!frame(&s)) return 1;
    name(&s, "Casa");
    s.screen = WIFI_CONNECTING;
    if (!frame(&s)) return 1;
    s.screen = WIFI_CONNECTED;
    if (!frame(&s)) return 1;
    s.screen = WIFI_ERROR;
    for (int i = 0; i < 4; i++) {
        s.error = (wifi_error)i;
        if (!frame(&s)) return 1;
    }
    return 0;
}
