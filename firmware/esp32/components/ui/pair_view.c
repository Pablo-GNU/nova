#include "ui/pair_view.h"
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

static void button(ui_canvas *c, wifi_rect r, const char *label)
{
    ui_round_rect(c, r.x, r.y, r.w, r.h, 8, KEY);
    ui_text_centered(c, r.x, r.y, r.w, r.h, UI_FONT_24, label, WHITE);
}

static void fingerprint(ui_canvas *c, const char *text)
{
    if (!text || strlen(text) != 96) return;
    for (int row = 0; row < 4; row++) {
        char line[30];
        for (int group = 0; group < 6; group++) {
            memcpy(line + group * 5, text + (row * 6 + group) * 4, 4);
            line[group * 5 + 4] = group == 5 ? 0 : ' ';
        }
        ui_text_centered(c, 8, 205 + row * 25, 304, 24, UI_FONT_16, line, WHITE);
    }
}

static void animation(ui_canvas *c, unsigned tick)
{
    for (unsigned i = 0; i < 3; i++) {
        ui_round_rect(c, 132 + (int)i * 24, 230, 8, 8, 4,
                      (tick / 4) % 3 == i ? ACCENT : MUTED);
    }
}

static void ready(ui_canvas *c, const pair_view *v)
{
    ui_text_centered(c, 8, 60, 304, 36, UI_FONT_24, v->name ? v->name : "", WHITE);
    ui_text_centered(c, 8, 100, 304, 28, UI_FONT_16, "En Nova, añade esta dirección", MUTED);
    ui_text_centered(c, 8, 130, 304, 36, UI_FONT_24, v->address ? v->address : "", WHITE);
    ui_text_centered(c, 8, 170, 304, 28, UI_FONT_16, "Compara la huella", MUTED);
    fingerprint(c, v->fingerprint);
}

void pair_view_draw(ui_canvas *c, const pair_view *v)
{
    ui_rect(c, 0, 0, 320, 480, BG);
    const char *title = "Preparando…";
    if (v->screen == PAIR_READY) title = "Emparejar con Nova";
    else if (v->screen == PAIR_ACTIVE) title = "Emparejando…";
    else if (v->screen == PAIR_BOUND) title = "Emparejada";
    else if (v->screen == PAIR_ERROR) title = "No se pudo emparejar";
    ui_text_centered(c, 0, 0, 320, 56, UI_FONT_24, title, WHITE);
    if (v->screen == PAIR_READY) {
        ready(c, v);
    } else if (v->screen == PAIR_BOUND) {
        ui_text_centered(c, 8, 100, 304, 56, UI_FONT_24, v->node_id ? v->node_id : "", WHITE);
        button(c, pair_view_accept_rect(), "Aceptar");
    } else if (v->screen == PAIR_ERROR) {
        ui_text_centered(c, 16, 100, 288, 30, UI_FONT_16,
                         pair_view_error_line(v->error_kind, 0), WHITE);
        ui_text_centered(c, 16, 130, 288, 30, UI_FONT_16,
                         pair_view_error_line(v->error_kind, 1), WHITE);
        button(c, pair_view_retry_rect(), "Reintentar");
    } else {
        if (v->screen == PAIR_PREPARING && v->waiting_clock) {
            ui_text_centered(c, 8, 120, 304, 32, UI_FONT_16,
                             "Esperando la hora de internet", WHITE);
        }
        animation(c, v->tick);
    }
    button(c, pair_view_wifi_rect(), "Cambiar wifi");
}
