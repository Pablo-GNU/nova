#include "ui/idle_view.h"
#include "ui/comic_draw.h"
#include "ui/name_text.h"

wifi_rect idle_view_button_rect(void)
{
    return (wifi_rect){20, 380, 280, 56};
}

int idle_view_hit(int x, int y)
{
    wifi_rect r = idle_view_button_rect();
    return x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
}

void idle_view_draw_themed(ui_canvas *c, const uint8_t *ssid, size_t length,
                           int gentleman, int clock_unsynchronised)
{
    if (!c || !c->pixels) {
        return;
    }
    char name[129];
    if (!ssid) {
        length = 0;
    }
    if (length > 32) {
        length = 32;
    }
    ui_name_text(name, ssid, length);
    const comic_theme *t = gentleman ? &comic_theme_gentle : &comic_theme_hood;
    comic_background(c, t, 0, 480);
    comic_sprite(c, 55, 164, gentleman ? &comic_gentle_rest : &comic_hood_rest, COMIC_GREY);
    if (clock_unsynchronised) {
        comic_burst(c, t, 15, 55, 290, 130);
        comic_text(c, 32, 75, 256, &comic_font_key, "HORA SIN SINCRONIZAR", t->ink);
        comic_text_box(c, 32, 105, 256, 3, &comic_font_body,
                       "No puedo conectarme ni emparejarme hasta tener una hora válida.",
                       t->ink);
    } else {
        comic_bubble(c, t, 15, 55, 290, 100, 185, 0);
        comic_text_box(c, 30, 85, 260, 2, &comic_font_title,
                       length ? name : "Sin conexión", t->ink);
    }
    wifi_rect r = idle_view_button_rect();
    comic_button(c, t, r.x, r.y, r.w - 3, r.h - 3,
                 clock_unsynchronised ? "Revisar Wi-Fi" : "Cambiar wifi", COMIC_BUTTON, 0);
}

void idle_view_draw(ui_canvas *c, const uint8_t *ssid, size_t length)
{
    idle_view_draw_themed(c, ssid, length, 0, 0);
}
