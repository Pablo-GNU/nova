#include "ui/wifi_view.h"
#include "ui/comic_draw.h"
#include "ui/name_text.h"

#include <string.h>

#define RGB(r, g, b) ((uint16_t)((((r) >> 3) << 11) | (((g) >> 2) << 5) | ((b) >> 3)))

static void button(ui_canvas *c, const wifi_setup *s, const comic_theme *t, wifi_button b,
                   const char *label, int enabled)
{
    wifi_rect r;
    if (!wifi_setup_button_rect(s, b, &r)) {
        return;
    }
    comic_button(c, t, r.x + 5, r.y + 3, r.w - 13, r.h - 6, label,
                 enabled ? COMIC_BUTTON : COMIC_BUTTON_DISABLED,
                 wifi_setup_button_pressed(s, b));
}

static void header(ui_canvas *c, const comic_theme *t, const char *title)
{
    ui_rect(c, 0, 0, 320, 48, t->ink);
    comic_text(c, 10, 12, 300, &comic_font_title, title, t->paper);
}

static void list(ui_canvas *c, const wifi_setup *s, const comic_theme *t)
{
    wifi_rect viewport;
    wifi_setup_area_rect(s, WIFI_AREA_LIST, &viewport);
    int old_top = c->clip_top;
    int old_bottom = c->clip_bottom;
    if (c->clip_top < viewport.y) {
        c->clip_top = viewport.y;
    }
    if (c->clip_bottom > viewport.y + viewport.h) {
        c->clip_bottom = viewport.y + viewport.h;
    }
    for (size_t i = 0; i <= s->count; i++) {
        wifi_rect r;
        wifi_setup_row_rect(s, i, &r);
        if (r.y + r.h <= viewport.y || r.y >= viewport.y + viewport.h) {
            continue;
        }
        ui_rect(c, 8, r.y + 3, 304, 50, t->ink);
        ui_rect(c, 11, r.y + 6, 298, 44,
                wifi_setup_row_pressed(s, i) ? t->accent : t->paper);
        if (i == s->count) {
            comic_text(c, 19, r.y + 16, 260, &comic_font_key, "Otra red…", t->ink);
        } else {
            const wifi_ap *ap = &s->aps[i];
            char name[129];
            ui_name_text(name, ap->ssid, ap->ssid_len);
            if (ap->saved) {
                wifi_rect f;
                comic_text_box(c, 19, r.y + 5, 177, 1, &comic_font_body, name, t->ink);
                comic_text(c, 19, r.y + 29, 180, &comic_font_label,
                           ap->in_range ? "Guardada" : "Fuera de alcance", t->ink);
                if (ap->in_range) {
                    int level = ap->rssi >= -55 ? 4 : ap->rssi >= -67 ? 3 : ap->rssi >= -78 ? 2 : 1;
                    const comic_icon *icons[] = {&comic_icon_wifi0, &comic_icon_wifi1,
                        &comic_icon_wifi2, &comic_icon_wifi3, &comic_icon_wifi4};
                    comic_icon_draw(c, 202, r.y + 16, icons[level], t->ink);
                }
                if (wifi_setup_row_forget_rect(s, i, &f)) {
                    comic_button(c, t, f.x + 5, f.y + 4, f.w - 13, f.h - 11, "Olvidar",
                                 COMIC_BUTTON, wifi_setup_row_forget_pressed(s, i));
                }
                continue;
            }
            comic_text_box(c, 19, r.y + (ap->security == WIFI_UNSUPPORTED || ap->open_twin ? 7 : 16),
                           218, 1, &comic_font_body, name, t->ink);
            if (ap->security == WIFI_UNSUPPORTED || ap->open_twin) {
                comic_text(c, 19, r.y + 29, 218, &comic_font_label,
                           ap->open_twin ? "Abierta, mismo nombre" : "No compatible", t->ink);
            }
            int level = ap->rssi >= -55 ? 4 : ap->rssi >= -67 ? 3 : ap->rssi >= -78 ? 2 : 1;
            const comic_icon *icons[] = {&comic_icon_wifi0, &comic_icon_wifi1, &comic_icon_wifi2,
                                         &comic_icon_wifi3, &comic_icon_wifi4};
            comic_icon_draw(c, 276, r.y + 16, icons[level], t->ink);
            if (ap->security == WIFI_SECURED) {
                comic_icon_draw(c, 247, r.y + 16, &comic_icon_lock, t->ink);
            }
        }
    }
    if (!s->count) {
        comic_text(c, 12, 72, 296, &comic_font_body, "No se han encontrado redes", t->paper);
    }
    c->clip_top = old_top;
    c->clip_bottom = old_bottom;
    ui_rect(c, 0, 0, 320, 56, t->ink);
    if (s->allow_close) {
        button(c, s, t, WIFI_BUTTON_CLOSE, "Volver", 1);
        comic_text(c, 97, 17, 215, &comic_font_title, "Elige tu wifi", t->paper);
    } else {
        comic_text(c, 12, 17, 296, &comic_font_title, "Elige tu wifi", t->paper);
    }
    ui_rect(c, 0, 424, 320, 56, t->ink);
    button(c, s, t, WIFI_BUTTON_RESCAN, "Buscar de nuevo", 1);
}

static void keyboard(ui_canvas *c, const wifi_setup *s, const comic_theme *t, int gentleman)
{
    uint16_t pale = gentleman ? RGB(0xfc, 0xd5, 0xe7) : RGB(0xdf, 0xf8, 0xa6);
    for (size_t i = 0; i < wifi_setup_key_count(s); i++) {
        wifi_key key;
        if (!wifi_setup_key_at(s, i, &key)) {
            continue;
        }
        wifi_rect r = key.rect;
        int special = key.kind != WIFI_KEY_CHAR && key.kind != WIFI_KEY_SPACE;
        int active = key.kind == WIFI_KEY_SHIFT && (s->page == 1 || s->page == 5);
        uint16_t fill = special ? pale : t->paper;
        if (active) {
            fill = t->accent;
        }
        if (wifi_setup_key_pressed(s, i)) {
            fill = active ? pale : t->accent;
        }
        ui_rect(c, r.x, r.y, r.w, r.h, t->ink);
        ui_rect(c, r.x + 1, r.y + 1, r.w - 2, r.h - 2, fill);
        const char *label = key.text;
        if (key.kind == WIFI_KEY_SHIFT && s->page >= 2 && s->page <= 3) {
            label = s->page == 2 ? "1/2" : "2/2";
        } else if (key.kind == WIFI_KEY_SHIFT) {
            if (active) {
                int center = r.x + r.w / 2;
                for (int row = 0; row < 8; row++) {
                    ui_rect(c, center - row, r.y + 13 + row, row * 2 + 1, 1, t->ink);
                }
                ui_rect(c, center - 3, r.y + 21, 7, 11, t->ink);
                if (s->caps_lock) {
                    ui_rect(c, center - 7, r.y + 35, 15, 2, t->ink);
                }
            } else {
                comic_icon_draw(c, r.x + (r.w - 24) / 2, r.y + 12, &comic_icon_shift, t->ink);
            }
            continue;
        } else if (key.kind == WIFI_KEY_DELETE) {
            comic_icon_draw(c, r.x + (r.w - 24) / 2, r.y + 12, &comic_icon_erase, t->ink);
            continue;
        } else if (key.kind == WIFI_KEY_MODE) {
            label = s->page < 2 ? "123" : "abc";
        } else if (key.kind == WIFI_KEY_EXTRA) {
            label = s->page >= 4 ? "abc" : "´";
        } else if (key.kind == WIFI_KEY_SPACE) {
            label = "espacio";
        }
        comic_text_center(c, r.x + 1, r.y + (r.h - comic_font_key.line_height) / 2,
                          r.w - 2, &comic_font_key, label, t->ink);
    }
}

static void field(ui_canvas *c, const wifi_setup *s, const comic_theme *t)
{
    wifi_rect r;
    char text[193];
    wifi_setup_field_rect(s, &r);
    ui_rect(c, r.x + 4, r.y + 2, r.w - 8, r.h - 4, t->ink);
    ui_rect(c, r.x + 7, r.y + 5, r.w - 14, r.h - 10, t->white);
    if (s->screen == WIFI_NAME) {
        ui_name_text(text, s->ssid, s->ssid_len);
    } else if (s->show_password) {
        size_t start = s->password_len;
        size_t visible = 18;
        while (start && visible) {
            start--;
            while (start && ((unsigned char)s->password[start] & 0xc0) == 0x80) {
                start--;
            }
            visible--;
        }
        memcpy(text, s->password + start, s->password_len - start);
        text[s->password_len - start] = 0;
    } else {
        size_t n = 0;
        for (size_t i = 0; i < s->password_len; i++) {
            if (((unsigned char)s->password[i] & 0xc0) != 0x80) {
                n++;
            }
        }
        if (n > 18) {
            n = 18;
        }
        for (size_t i = 0; i < n; i++) {
            memcpy(text + i * 3, "•", 3);
        }
        text[n * 3] = 0;
    }
    comic_text(c, r.x + 12, r.y + 13, r.w - 24, &comic_font_key, text, t->ink);
    if (s->screen == WIFI_PASSWORD) {
        button(c, s, t, WIFI_BUTTON_SHOW, s->show_password ? "Ocultar" : "Mostrar", 1);
    }
    ui_rect(c, 0, 98, 320, 36, t->paper);
    const char *note = s->screen == WIFI_NAME ? "Escribe el nombre de la red." :
        "La contraseña no sale de este dispositivo.";
    comic_text_box(c, 8, 95, 304, 2, &comic_font_body, note, t->ink);
}

static void progress(ui_canvas *c, const comic_theme *t, const char *title,
                     const char *name, unsigned tick, int gentleman)
{
    const comic_image *hood[] = {&comic_hood_think0, &comic_hood_think1, &comic_hood_think2};
    const comic_image *gentle[] = {&comic_gentle_think0, &comic_gentle_think1,
                                   &comic_gentle_think2};
    unsigned frame = (tick / 4) % 3;
    comic_sprite(c, 55, 164, gentleman ? gentle[frame] : hood[frame], COMIC_NORMAL);
    header(c, t, title);
    comic_cloud(c, t, 45, 80, 230, 105);
    comic_text_center(c, 65, 110, 190, &comic_font_title, name, t->ink);
    const char *dots[] = {"·", "··", "···"};
    comic_text_center(c, 80, 140, 160, &comic_font_title, dots[(tick / 4) % 3], t->ink);
}

void wifi_view_draw_themed(ui_canvas *c, const wifi_setup *s, unsigned tick, int gentleman)
{
    if (!c || !c->pixels || !s) {
        return;
    }
    const comic_theme *t = gentleman ? &comic_theme_gentle : &comic_theme_hood;
    char name[129];
    ui_name_text(name, s->ssid, s->ssid_len);
    comic_background(c, t, 0, 480);
    switch (s->screen) {
    case WIFI_SEARCHING:
        progress(c, t, "Buscando redes…", "Buscando", tick, gentleman);
        break;
    case WIFI_LIST:
        list(c, s, t);
        break;
    case WIFI_NAME:
    case WIFI_PASSWORD:
        if (s->screen == WIFI_NAME) {
            header(c, t, "Nombre de la red");
        } else {
            const char *prefix = "Contraseña · ";
            header(c, t, prefix);
            int x = 10 + comic_text_width(&comic_font_title, prefix);
            comic_text_box(c, x, 12, 310 - x, 1, &comic_font_title, name, t->paper);
        }
        field(c, s, t);
        keyboard(c, s, t, gentleman);
        button(c, s, t, WIFI_BUTTON_CANCEL, "Cancelar", 1);
        button(c, s, t, WIFI_BUTTON_CONFIRM,
               s->screen == WIFI_NAME ? "Siguiente" : "Conectar", wifi_setup_can_confirm(s));
        break;
    case WIFI_CONNECTING:
        progress(c, t, "Conectando a", name, tick, gentleman);
        button(c, s, t, WIFI_BUTTON_OTHER_NETWORK, "Elegir otra red", 1);
        break;
    case WIFI_CONNECTED:
        header(c, t, "Conectado");
        comic_bubble(c, t, 15, 70, 290, 100, 160, 0);
        comic_text_center(c, 30, 104, 260, &comic_font_title, name, t->ink);
        button(c, s, t, WIFI_BUTTON_CONTINUE, "Continuar", 1);
        break;
    case WIFI_FORGET:
        header(c, t, "Olvidar red");
        comic_bubble(c, t, 15, 65, 290, 105, 160, 0);
        comic_text_box(c, 32, 83, 256, 1, &comic_font_body, name, t->ink);
        comic_text_center(c, 25, 117, 270, &comic_font_title, "¿Olvidar esta red?", t->ink);
        button(c, s, t, WIFI_BUTTON_CANCEL, "Cancelar", 1);
        button(c, s, t, WIFI_BUTTON_FORGET, "Olvidar", 1);
        break;
    case WIFI_FORGET_FAILED:
        header(c, t, "Olvidar red");
        comic_burst(c, t, 15, 65, 290, 100);
        comic_text_box(c, 35, 91, 250, 2, &comic_font_title,
                       "No se ha podido olvidar la red", t->ink);
        button(c, s, t, WIFI_BUTTON_CONTINUE, "Continuar", 1);
        break;
    case WIFI_ERROR: {
        static const char *const errors[] = {"La contraseña no es correcta",
            "No se encuentra la red", "La red no da dirección a la placa", "La red no responde"};
        unsigned e = (unsigned)s->error <= WIFI_TIMEOUT ? (unsigned)s->error : 0;
        header(c, t, "Error de conexión");
        comic_burst(c, t, 15, 65, 290, 100);
        comic_text_box(c, 35, 91, 250, 2, &comic_font_title, errors[e], t->ink);
        button(c, s, t, WIFI_BUTTON_RETRY, "Reintentar", 1);
        button(c, s, t, WIFI_BUTTON_CHOOSE, "Elegir otra red", 1);
        break;
    }
    }
}

void wifi_view_draw(ui_canvas *c, const wifi_setup *s, unsigned tick)
{
    wifi_view_draw_themed(c, s, tick, 0);
}
