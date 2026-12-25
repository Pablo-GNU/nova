#include "ui/wifi_view.h"

#include <string.h>

#define BG 0x0842
#define PANEL 0x18e3
#define KEY 0x2965
#define ACCENT 0x05bf
#define WHITE 0xffff
#define MUTED 0x8c71
#define DARK 0x4a49

/* Copy only complete UTF-8 glyphs supported by the font; replace all others. */
static void name_text(char out[129], const uint8_t *bytes, size_t len)
{
    size_t i = 0, n = 0;
    while (i < len) {
        unsigned b = bytes[i];
        uint32_t cp = b;
        size_t count = 1;
        if (b >= 0xc2 && b <= 0xdf) {
            cp = b & 31;
            count = 2;
        } else if (b >= 0xe0 && b <= 0xef) {
            cp = b & 15;
            count = 3;
        } else if (b >= 0xf0 && b <= 0xf4) {
            cp = b & 7;
            count = 4;
        } else if (b < 32 || b >= 127) {
            cp = '?';
        }
        int valid = i + count <= len;
        for (size_t j = 1; valid && j < count; j++) {
            if ((bytes[i + j] & 0xc0) != 0x80) valid = 0;
            else cp = (cp << 6) | (bytes[i + j] & 63);
        }
        if (valid && count > 1 &&
            ((count == 2 && cp < 0x80) || (count == 3 && cp < 0x800) ||
             (count == 4 && cp < 0x10000) || (cp >= 0xd800 && cp <= 0xdfff) ||
             cp > 0x10ffff)) valid = 0;
        if (!valid || (cp != '?' && ui_glyph(UI_FONT_24, cp) == ui_glyph(UI_FONT_24, '?'))) {
            out[n++] = '?';
            i += valid ? count : 1;
        } else if (count == 1 && cp == '?' && b != '?') {
            out[n++] = '?';
            i++;
        } else {
            for (size_t j = 0; j < count; j++) out[n++] = (char)bytes[i++];
        }
    }
    out[n] = 0;
}

static void fill(ui_canvas *c, wifi_rect r, uint16_t color)
{
    ui_rect(c, r.x, r.y, r.w, r.h, color);
}

static void label(ui_canvas *c, wifi_rect r, ui_font font, const char *text, uint16_t color)
{
    ui_text_centered(c, r.x, r.y, r.w, r.h, font, text, color);
}

static void button(ui_canvas *c, const wifi_setup *s, wifi_button b, const char *text,
                   int enabled)
{
    wifi_rect r;
    if (!wifi_setup_button_rect(s, b, &r)) return;
    uint16_t color = !enabled ? PANEL : wifi_setup_button_pressed(s, b) ? ACCENT : KEY;
    ui_round_rect(c, r.x + 3, r.y + 3, r.w - 6, r.h - 6, 8, color);
    label(c, r, b == WIFI_BUTTON_SHOW ? UI_FONT_16 : UI_FONT_24,
          text, enabled ? WHITE : MUTED);
}

static void draw_signal(ui_canvas *c, wifi_rect r, int rssi, uint16_t color)
{
    int bars = rssi >= -55 ? 4 : rssi >= -67 ? 3 : rssi >= -78 ? 2 : 1;
    for (int i = 0; i < 4; i++) {
        int h = 5 + i * 5;
        ui_rect(c, r.x + r.w - 29 + i * 6, r.y + 37 - h, 4, h, i < bars ? color : DARK);
    }
}

static void draw_lock(ui_canvas *c, wifi_rect r, uint16_t color)
{
    int x = r.x + r.w - 53, y = r.y + 19;
    ui_round_rect(c, x + 2, y - 6, 10, 12, 4, color);
    ui_rect(c, x + 4, y - 4, 6, 8, PANEL);
    ui_round_rect(c, x, y, 14, 12, 2, color);
}

static void draw_list(ui_canvas *c, const wifi_setup *s)
{
    wifi_rect r, viewport, header;
    wifi_setup_area_rect(s, WIFI_AREA_LIST, &viewport);
    for (size_t i = 0; i <= s->count; i++) {
        wifi_setup_row_rect(s, i, &r);
        if (r.y + r.h <= viewport.y || r.y >= viewport.y + viewport.h) continue;
        if (wifi_setup_row_pressed(s, i)) fill(c, r, KEY);
        if (i == s->count) {
            ui_text(c, r.x + 12, r.y + 16, r.w - 24, UI_FONT_24, "Otra red…", ACCENT);
        } else {
            char text[129];
            const wifi_ap *ap = &s->aps[i];
            uint16_t color = ap->security == WIFI_UNSUPPORTED ? MUTED : WHITE;
            name_text(text, ap->ssid, ap->ssid_len);
            ui_text(c, r.x + 12, r.y + (ap->security == WIFI_UNSUPPORTED ? 4 : 16),
                    r.w - 82, UI_FONT_24, text, color);
            if (ap->security == WIFI_UNSUPPORTED) {
                ui_text(c, r.x + 12, r.y + 30, r.w - 82, UI_FONT_16, "No compatible", MUTED);
            }
            draw_signal(c, r, ap->rssi, color);
            if (ap->security == WIFI_SECURED) draw_lock(c, r, color);
        }
        ui_rect(c, r.x + 8, r.y + r.h - 1, r.w - 16, 1, PANEL);
    }
    if (!s->count) {
        ui_text(c, viewport.x + 12, viewport.y + 18, viewport.w - 24, UI_FONT_16,
                "No se han encontrado redes", MUTED);
    }
    /* Rows are painted first; the opaque header and footer clip their overflow. */
    wifi_setup_area_rect(s, WIFI_AREA_HEADER, &header);
    fill(c, header, BG);
    if (s->allow_close) {
        header.x = 88;
        header.w = 232;
        button(c, s, WIFI_BUTTON_CLOSE, "Volver", 1);
    }
    label(c, header, UI_FONT_24, "Elige tu wifi", WHITE);
    wifi_setup_button_rect(s, WIFI_BUTTON_RESCAN, &r);
    fill(c, r, BG);
    button(c, s, WIFI_BUTTON_RESCAN, "Buscar de nuevo", 1);
}

static void draw_keyboard(ui_canvas *c, const wifi_setup *s)
{
    wifi_key k;
    for (size_t i = 0; i < wifi_setup_key_count(s); i++) {
        if (!wifi_setup_key_at(s, i, &k)) continue;
        uint16_t color = wifi_setup_key_pressed(s, i) ? ACCENT : KEY;
        ui_round_rect(c, k.rect.x + 1, k.rect.y + 2, k.rect.w - 2, k.rect.h - 4, 4, color);
        char text[2] = {k.character, 0};
        const char *name = text;
        if (k.kind == WIFI_KEY_SHIFT) name = s->page < 2 ? "May" : "1/2";
        else if (k.kind == WIFI_KEY_MODE) name = s->page < 2 ? "123" : "abc";
        else if (k.kind == WIFI_KEY_DELETE) name = "Borrar";
        else if (k.kind == WIFI_KEY_SPACE) name = "Espacio";
        ui_font f = k.kind == WIFI_KEY_CHAR ? UI_FONT_24 : UI_FONT_16;
        label(c, k.rect, f, name, WHITE);
    }
}

static void draw_field(ui_canvas *c, const wifi_setup *s)
{
    wifi_rect r, sub;
    char text[193];
    wifi_setup_field_rect(s, &r);
    ui_round_rect(c, r.x + 3, r.y + 3, r.w - 6, r.h - 6, 6, PANEL);
    if (s->screen == WIFI_NAME) {
        name_text(text, s->ssid, s->ssid_len);
    } else if (s->show_password) {
        size_t visible = (size_t)((r.w - 24) / ui_font_width(UI_FONT_24));
        size_t start = s->password_len > visible ? s->password_len - visible : 0;
        memcpy(text, s->password + start, s->password_len - start);
        text[s->password_len - start] = 0;
    } else {
        size_t visible = (size_t)((r.w - 24) / ui_font_width(UI_FONT_24));
        size_t n = s->password_len < visible ? s->password_len : visible;
        for (size_t i = 0; i < n; i++) memcpy(text + i * 3, "•", 3);
        text[n * 3] = 0;
    }
    ui_text(c, r.x + 12, r.y + 12, r.w - 24, UI_FONT_24, text, WHITE);
    if (s->screen == WIFI_PASSWORD) {
        char ssid[129];
        name_text(ssid, s->ssid, s->ssid_len);
        wifi_setup_area_rect(s, WIFI_AREA_SUBTITLE, &sub);
        ui_text(c, sub.x, sub.y + 4, sub.w, UI_FONT_24, ssid, MUTED);
        button(c, s, WIFI_BUTTON_SHOW, s->show_password ? "Ocultar" : "Ver", 1);
        if ((s->password_len > 0 && s->password_len < 8) ||
            (s->secured && s->password_len < 8)) {
            wifi_setup_area_rect(s, WIFI_AREA_NOTE, &sub);
            ui_text(c, sub.x, sub.y + 8, sub.w, UI_FONT_16, "Mínimo 8 caracteres", MUTED);
        }
    }
}

static void draw_animation(ui_canvas *c, const wifi_setup *s, unsigned tick)
{
    wifi_rect r;
    wifi_setup_area_rect(s, WIFI_AREA_ANIMATION, &r);
    for (unsigned i = 0; i < 3; i++) {
        ui_round_rect(c, r.x + 20 + (int)i * 24, r.y + 8, 8, 8, 4,
                      (tick / 4) % 3 == i ? ACCENT : DARK);
    }
}

void wifi_view_draw(ui_canvas *c, const wifi_setup *s, unsigned tick)
{
    wifi_rect header, r;
    char name[129];
    fill(c, (wifi_rect){0, 0, 320, 480}, BG);
    wifi_setup_area_rect(s, WIFI_AREA_HEADER, &header);
    name_text(name, s->ssid, s->ssid_len);
    switch (s->screen) {
    case WIFI_SEARCHING:
        label(c, header, UI_FONT_24, "Buscando redes…", WHITE);
        draw_animation(c, s, tick);
        break;
    case WIFI_LIST:
        draw_list(c, s);
        break;
    case WIFI_NAME:
    case WIFI_PASSWORD:
        label(c, header, UI_FONT_24,
              s->screen == WIFI_NAME ? "Nombre de la red" : "Contraseña", WHITE);
        draw_field(c, s);
        button(c, s, WIFI_BUTTON_CANCEL, "Cancelar", 1);
        button(c, s, WIFI_BUTTON_CONFIRM,
               s->screen == WIFI_NAME ? "Siguiente" : "Conectar", wifi_setup_can_confirm(s));
        draw_keyboard(c, s);
        break;
    case WIFI_CONNECTING:
        label(c, header, UI_FONT_24, "Conectando a", WHITE);
        wifi_setup_area_rect(s, WIFI_AREA_MESSAGE, &r);
        label(c, r, UI_FONT_24, name, WHITE);
        draw_animation(c, s, tick);
        break;
    case WIFI_CONNECTED:
        label(c, header, UI_FONT_24, "Conectado", WHITE);
        wifi_setup_area_rect(s, WIFI_AREA_MESSAGE, &r);
        label(c, r, UI_FONT_24, name, WHITE);
        button(c, s, WIFI_BUTTON_CONTINUE, "Continuar", 1);
        break;
    case WIFI_ERROR: {
        static const char *const errors[][2] = {
            {"La contraseña no es", "correcta"}, {"No se encuentra la red", ""},
            {"La red no da dirección", "a la placa"}, {"La red no responde", ""}
        };
        unsigned e = (unsigned)s->error <= WIFI_TIMEOUT ? (unsigned)s->error : 0;
        wifi_setup_area_rect(s, WIFI_AREA_MESSAGE, &r);
        ui_text_centered(c, r.x, r.y + 8, r.w, 32, UI_FONT_24, errors[e][0], WHITE);
        ui_text_centered(c, r.x, r.y + 40, r.w, 32, UI_FONT_24, errors[e][1], WHITE);
        button(c, s, WIFI_BUTTON_RETRY, "Reintentar", 1);
        button(c, s, WIFI_BUTTON_CHOOSE, "Elegir otra red", 1);
        break;
    }
    }
}
