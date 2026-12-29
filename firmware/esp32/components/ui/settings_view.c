#include "ui/settings_view.h"
#include "ui/comic_draw.h"

#include <stdio.h>
#include <string.h>

typedef struct {
    int x, y, w, h;
} settings_rect;

static const settings_rect buttons[] = {
    {0, 0, 0, 0}, {254, 12, 50, 44}, {208, 69, 46, 44}, {260, 69, 46, 44},
    {214, 124, 90, 44}, {214, 179, 90, 44}, {214, 308, 90, 44}, {214, 363, 90, 44},
    {145, 12, 100, 44}
};

settings_hit settings_view_hit(int x, int y)
{
    for (int i = SETTINGS_HIT_BACK; i <= SETTINGS_HIT_LINKS; i++) {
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

static const comic_font *tailscale_name(char *out, size_t capacity, const char *name)
{
    if (!name) name = "";
    size_t length = strlen(name);
    if (length && name[length - 1] == '.') length--;
    if (length >= capacity) length = capacity - 1;
    while (length && ((unsigned char)name[length] & 0xc0) == 0x80) length--;
    memcpy(out, name, length);
    out[length] = 0;
    if (comic_text_width(&comic_font_body, out) <= 286) return &comic_font_body;
    if (comic_text_width(&comic_font_label, out) <= 286) return &comic_font_label;
    int suffix = comic_text_width(&comic_font_label, "…");
    do {
        do { length--; } while (length && ((unsigned char)out[length] & 0xc0) == 0x80);
        out[length] = 0;
    } while (length && comic_text_width(&comic_font_label, out) + suffix > 286);
    memcpy(out + length, "…", 4);
    return &comic_font_label;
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
    button(c, t, SETTINGS_HIT_LINKS, "Vínculos", v);
    button(c, t, SETTINGS_HIT_BACK, "", v);
    comic_icon_draw(c, 267, 22, &comic_icon_back, t->ink);
    const int separators[] = {64, 119, 174, 229, 303, 358, 413};
    for (unsigned i = 0; i < sizeof(separators) / sizeof(separators[0]); i++) {
        ui_rect(c, 17, separators[i], 286, 2, t->dot);
    }
    char volume[16];
    snprintf(volume, sizeof(volume), "%u %%", v->volume > 100 ? 100 : v->volume);
    comic_text(c, 17, 68, 180, &comic_font_title, "Volumen", t->ink);
    comic_text(c, 17, 91, 180, &comic_font_body, volume, t->ink);
    button(c, t, SETTINGS_HIT_VOLUME_DOWN, "", v);
    comic_icon_draw(c, 219, 79, &comic_icon_minus, t->ink);
    button(c, t, SETTINGS_HIT_VOLUME_UP, "", v);
    comic_icon_draw(c, 271, 79, &comic_icon_plus, t->ink);
    comic_text(c, 17, 123, 180, &comic_font_title, "Micrófono", t->ink);
    comic_text(c, 17, 146, 180, &comic_font_body, v->muted ? "Silenciado" : "Activo", t->ink);
    button(c, t, SETTINGS_HIT_MUTE, v->muted ? "Activar" : "Silenciar", v);
    comic_text(c, 17, 178, 180, &comic_font_title, "Wi-Fi", t->ink);
    char network[132];
    network_label(network, sizeof(network), v->network_name);
    comic_text(c, 17, 201, 180, &comic_font_body, network, t->ink);
    button(c, t, SETTINGS_HIT_WIFI, "Cambiar", v);
    comic_text(c, 17, 233, 286, &comic_font_title, "Tailscale", t->ink);
    const char *ts_state = "No disponible";
    switch (v->tailscale) {
    case SETTINGS_TAILSCALE_OFF: ts_state = "Sin conexión"; break;
    case SETTINGS_TAILSCALE_CONNECTING: ts_state = "Conectando…"; break;
    case SETTINGS_TAILSCALE_LOGIN: ts_state = "Pendiente de aprobar"; break;
    case SETTINGS_TAILSCALE_CONNECTED: ts_state = "Conectado"; break;
    default: break;
    }
    char ts_line[96];
    if (v->tailscale == SETTINGS_TAILSCALE_CONNECTED && v->tailscale_ip && *v->tailscale_ip) {
        snprintf(ts_line, sizeof(ts_line), "%s · %s", ts_state, v->tailscale_ip);
        ts_state = ts_line;
    }
    const comic_font *state_font = comic_text_width(&comic_font_body, ts_state) <= 286 ?
        &comic_font_body : &comic_font_label;
    comic_text(c, 17, 256, 286, state_font, ts_state, t->ink);
    if (v->tailscale == SETTINGS_TAILSCALE_CONNECTED) {
        char name[258];
        const comic_font *name_font = tailscale_name(name, sizeof(name), v->tailscale_name);
        comic_text(c, 17, 274, 286, name_font, name, t->ink);
    }
    comic_text(c, 17, 307, 180, &comic_font_title, "Avatar", t->ink);
    comic_text(c, 17, 330, 180, &comic_font_body,
               v->gentleman ? "Gentleman" : "PabloGNU", t->ink);
    button(c, t, SETTINGS_HIT_AVATAR, "Cambiar", v);
    comic_text(c, 17, 362, 180, &comic_font_title, "No molestar", t->ink);
    const char *state = !v->quiet_supported ? "Sin conexión" :
        v->quiet ? "Activado" : "Desactivado";
    comic_text(c, 17, 385, 180, &comic_font_body, state, t->ink);
    button(c, t, SETTINGS_HIT_QUIET, v->quiet ? "Quitar" : "Activar", v);
    const char *note = v->quiet_failed ? "No se pudo cambiar No molestar." :
        v->style_failed ? "No se pudo cambiar el avatar." :
        "El avatar cambia en todos tus dispositivos.";
    comic_text_box(c, 17, 420, 286, 2, &comic_font_body, note, t->ink);
}
