#include "ui/idle_view.h"
#include <string.h>

wifi_rect idle_view_button_rect(void)
{
    return (wifi_rect){20, 380, 280, 56};
}

int idle_view_hit(int x, int y)
{
    wifi_rect r = idle_view_button_rect();
    return x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
}

void idle_view_draw(ui_canvas *c, const uint8_t *ssid, size_t length)
{
    char name[33];
    if (!ssid) length = 0;
    if (length > 32) length = 32;
    for (size_t i = 0; i < length; i++) {
        name[i] = ssid[i] >= 32 && ssid[i] < 127 ? (char)ssid[i] : '?';
    }
    name[length] = 0;
    ui_rect(c, 0, 0, 320, 480, 0x0842);
    ui_text_centered(c, 12, 100, 296, 56, UI_FONT_24,
                     length ? name : "Sin conexión", 0xffff);
    wifi_rect r = idle_view_button_rect();
    ui_round_rect(c, r.x, r.y, r.w, r.h, 8, 0x2965);
    ui_text_centered(c, r.x, r.y, r.w, r.h, UI_FONT_24, "Cambiar wifi", 0xffff);
}
