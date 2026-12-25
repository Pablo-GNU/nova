#include "ui/pair_view.h"
#include "ui/comic_draw.h"
#include <string.h>

#define BG 0x0842
#define KEY 0x2965
#define WHITE 0xffff
#define MUTED 0x8c71
#define ACCENT 0x05bf

wifi_rect pair_view_retry_rect(void)
{
    return (wifi_rect){20, 310, 280, 56};
}

wifi_rect pair_view_accept_rect(void)
{
    return (wifi_rect){20, 310, 280, 56};
}

wifi_rect pair_view_wifi_rect(void)
{
    return (wifi_rect){20, 400, 280, 56};
}

static int hit(wifi_rect r, int x, int y)
{
    return x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
}

int pair_view_retry_hit(int x, int y)
{
    return hit(pair_view_retry_rect(), x, y);
}

int pair_view_accept_hit(int x, int y)
{
    return hit(pair_view_accept_rect(), x, y);
}

int pair_view_wifi_hit(int x, int y)
{
    return hit(pair_view_wifi_rect(), x, y);
}

const char *pair_view_error_line(pair_view_error error, unsigned line)
{
    static const char *const lines[][2] = {
        {"No se pudieron leer o guardar", "los datos de Nova"},
        {"Falta memoria para emparejar", ""},
        {"No se pudo abrir la conexión", ""}
    };
    if ((unsigned)error > PAIR_VIEW_NETWORK || line > 1) return "";
    return lines[error][line];
}

static pair_button pair_button_at(pair_screen screen, int x, int y)
{
    if (pair_view_wifi_hit(x, y)) return PAIR_BUTTON_WIFI;
    if (screen == PAIR_ERROR && pair_view_retry_hit(x, y)) return PAIR_BUTTON_RETRY;
    if (screen == PAIR_BOUND && pair_view_accept_hit(x, y)) return PAIR_BUTTON_ACCEPT;
    return PAIR_BUTTON_NONE;
}

void pair_touch_down(pair_touch *touch, pair_screen screen, int x, int y)
{
    touch->screen = screen;
    touch->button = pair_button_at(screen, x, y);
    touch->down = 1;
}

pair_button pair_touch_up(pair_touch *touch, pair_screen screen, int x, int y)
{
    pair_button result = PAIR_BUTTON_NONE;
    if (touch->down && touch->screen == screen && touch->button == pair_button_at(screen, x, y)) {
        result = touch->button;
    }
    touch->down = 0;
    touch->button = PAIR_BUTTON_NONE;
    return result;
}

static void button(ui_canvas *c, const comic_theme *t, wifi_rect r, const char *label)
{
    comic_button(c, t, r.x, r.y, r.w - 3, r.h - 3, label, COMIC_BUTTON, 0);
}

static void fingerprint(ui_canvas *c, const comic_theme *t, const char *text)
{
    if (!text || strlen(text) != 96) {
        return;
    }
    for (int i = 0; i < 96; i++) {
        char glyph[2] = {text[i], 0};
        int x = 20 + (i % 16) * 16 + (i % 16 / 4) * 8;
        int y = 202 + (i / 16) * 25;
        comic_text_center(c, x, y, 16, &comic_font_key, glyph, t->ink);
    }
}

static void ready(ui_canvas *c, const comic_theme *t, const pair_view *v)
{
    comic_text_box(c, 20, 60, 280, 2, &comic_font_title, v->name ? v->name : "", t->ink);
    comic_text(c, 20, 110, 280, &comic_font_body, "En Nova, añade esta dirección", t->ink);
    comic_text_box(c, 20, 135, 280, 2, &comic_font_key,
                   v->address ? v->address : "", t->ink);
    comic_text(c, 20, 178, 280, &comic_font_body, "Compara la huella", t->ink);
    fingerprint(c, t, v->fingerprint);
}

void pair_view_draw_themed(ui_canvas *c, const pair_view *v, int gentleman)
{
    if (!c || !c->pixels || !v) {
        return;
    }
    const comic_theme *t = gentleman ? &comic_theme_gentle : &comic_theme_hood;
    ui_rect(c, 0, 0, 320, 480, t->ink);
    ui_rect(c, 5, 5, 310, 470, t->paper);
    comic_text(c, 20, 20, 280, &comic_font_title, "EMPAREJAR", t->ink);
    ui_rect(c, 20, 49, 280, 2, t->dot);
    if (v->screen == PAIR_READY) {
        ready(c, t, v);
    } else if (v->screen == PAIR_BOUND) {
        comic_text(c, 20, 67, 280, &comic_font_title, "Emparejada", t->ink);
        comic_text_box(c, 20, 105, 280, 2, &comic_font_key,
                       v->node_id ? v->node_id : "", t->ink);
        button(c, t, pair_view_accept_rect(), "Aceptar");
    } else if (v->screen == PAIR_ERROR) {
        comic_text(c, 20, 67, 280, &comic_font_title, "No se pudo emparejar", t->ink);
        comic_text_box(c, 20, 110, 280, 2, &comic_font_body,
                       pair_view_error_line(v->error_kind, 0), t->ink);
        comic_text_box(c, 20, 150, 280, 2, &comic_font_body,
                       pair_view_error_line(v->error_kind, 1), t->ink);
        button(c, t, pair_view_retry_rect(), "Reintentar");
    } else if (v->screen == PAIR_PREPARING && v->waiting_clock) {
        comic_text(c, 20, 70, 280, &comic_font_key, "HORA SIN SINCRONIZAR", t->ink);
        comic_text_box(c, 20, 105, 280, 2, &comic_font_body,
                       "Esperando la hora de internet", t->ink);
        comic_text_box(c, 20, 155, 280, 3, &comic_font_body,
                       "No puedo conectarme ni emparejarme hasta tener una hora válida.",
                       t->ink);
    } else {
        const char *message = v->screen == PAIR_ACTIVE ? "Emparejando…" : "Preparando…";
        comic_text(c, 20, 70, 280, &comic_font_title, message, t->ink);
        for (unsigned i = 0; i < 3; i++) {
            ui_round_rect(c, 132 + (int)i * 24, 230, 8, 8, 4,
                          (v->tick / 4) % 3 == i ? t->accent : t->dot);
        }
    }
    button(c, t, pair_view_wifi_rect(),
           v->screen == PAIR_PREPARING && v->waiting_clock ? "Revisar Wi-Fi" : "Cambiar wifi");
}

void pair_view_draw(ui_canvas *c, const pair_view *v)
{
    pair_view_draw_themed(c, v, 0);
}
