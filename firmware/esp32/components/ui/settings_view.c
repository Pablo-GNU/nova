#include "ui/settings_view.h"
#include "ui/comic_draw.h"

#include <stdio.h>
#include <string.h>

typedef struct {
    int x, y, w, h;
} settings_rect;

static const settings_rect buttons[] = {
    {0, 0, 0, 0}, {254, 15, 50, 48}, {208, 75, 48, 48}, {258, 75, 48, 48},
    {214, 144, 90, 48}, {214, 213, 90, 48}, {214, 282, 90, 48}, {214, 351, 90, 48}
};

settings_hit settings_view_hit(int x, int y)
{
    for (int i = SETTINGS_HIT_BACK; i <= SETTINGS_HIT_QUIET; i++) {
        settings_rect r = buttons[i];
        if (x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h) {
            return (settings_hit)i;
        }
    }
    return SETTINGS_HIT_NONE;
}

static void button(ui_canvas *c, const comic_theme *t, settings_hit hit, const char *label,
                   const settings_view *v)
{
    settings_rect r = buttons[hit];
    comic_button(c, t, r.x, r.y, r.w, r.h, label, COMIC_BUTTON, v->pressed == hit);
}

static void network_label(char *out, size_t capacity, const char *name)
{
    if (!name || !*name) {
        name = "Sin conexión";
    }
    size_t len = strlen(name);
    if (len >= capacity) {
        len = capacity - 1;
        while (len && ((unsigned char)name[len] & 0xc0) == 0x80) {
            len--;
        }
    }
    memcpy(out, name, len);
    out[len] = '\0';
    while (comic_text_width(&comic_font_body, out) > 180 && len) {
        do {
            len--;
        } while (len && ((unsigned char)out[len] & 0xc0) == 0x80);
        out[len] = '\0';
    }
    if (len < strlen(name)) {
        while (len && comic_text_width(&comic_font_body, out) > 164) {
            do {
                len--;
            } while (len && ((unsigned char)out[len] & 0xc0) == 0x80);
            out[len] = '\0';
        }
        if (len + 4 <= capacity) {
            memcpy(out + len, "…", 4);
        }
    }
}

void settings_view_draw(ui_canvas *c, const settings_view *v)
{
    if (!c || !c->pixels || !v) {
        return;
    }
    const comic_theme *t = v->gentleman ? &comic_theme_gentle : &comic_theme_hood;
    ui_rect(c, 0, 0, 320, 480, t->ink);
    ui_rect(c, 5, 5, 310, 470, t->paper);
    comic_text(c, 17, 26, 220, &comic_font_title, "AJUSTES", t->ink);
    button(c, t, SETTINGS_HIT_BACK, "", v);
    comic_icon_draw(c, 267, 27, &comic_icon_back, t->ink);
    for (int y = 63; y <= 339; y += 69) {
        ui_rect(c, 17, y, 286, 2, t->dot);
    }
    char volume[16];
    snprintf(volume, sizeof(volume), "%u %%", v->volume > 100 ? 100 : v->volume);
    comic_text(c, 17, 78, 180, &comic_font_title, "Volumen", t->ink);
    comic_text(c, 17, 103, 180, &comic_font_body, volume, t->ink);
    button(c, t, SETTINGS_HIT_VOLUME_DOWN, "", v);
    comic_icon_draw(c, 220, 87, &comic_icon_minus, t->ink);
    button(c, t, SETTINGS_HIT_VOLUME_UP, "", v);
    comic_icon_draw(c, 270, 87, &comic_icon_plus, t->ink);
    comic_text(c, 17, 147, 180, &comic_font_title, "Micrófono", t->ink);
    comic_text(c, 17, 172, 180, &comic_font_body, v->muted ? "Silenciado" : "Activo", t->ink);
    button(c, t, SETTINGS_HIT_MUTE, v->muted ? "Activar" : "Silenciar", v);
    comic_text(c, 17, 216, 180, &comic_font_title, "Wi-Fi", t->ink);
    char network[132];
    network_label(network, sizeof(network), v->network_name);
    comic_text(c, 17, 241, 180, &comic_font_body, network, t->ink);
    button(c, t, SETTINGS_HIT_WIFI, "Cambiar", v);
    comic_text(c, 17, 285, 180, &comic_font_title, "Avatar", t->ink);
    comic_text(c, 17, 310, 180, &comic_font_body,
               v->gentleman ? "Gentleman" : "PabloGNU", t->ink);
    button(c, t, SETTINGS_HIT_AVATAR, "Cambiar", v);
    comic_text(c, 17, 354, 180, &comic_font_title, "No molestar", t->ink);
    const char *state = !v->quiet_supported ? "Sin conexión" :
        v->quiet ? "Activado" : "Desactivado";
    comic_text(c, 17, 379, 180, &comic_font_body, state, t->ink);
    button(c, t, SETTINGS_HIT_QUIET, v->quiet ? "Quitar" : "Activar", v);
    const char *note = v->quiet_failed ? "No se pudo cambiar No molestar." :
        v->style_failed ? "No se pudo cambiar el avatar." :
        "El avatar cambia en todos tus dispositivos.";
    comic_text_box(c, 17, 420, 286, 2, &comic_font_body, note, t->ink);
}
