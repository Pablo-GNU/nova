#include "ui/pair_view.h"
#include <string.h>

#define BG 0x0842
#define KEY 0x2965
#define WHITE 0xffff
#define MUTED 0x8c71

wifi_rect pair_view_retry_rect(void)
{
    return (wifi_rect){20, 310, 280, 56};
}

int pair_view_retry_hit(int x, int y)
{
    wifi_rect r = pair_view_retry_rect();
    return x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
}

static void button(ui_canvas *c, wifi_rect r, const char *label)
{
    ui_round_rect(c, r.x, r.y, r.w, r.h, 8, KEY);
    ui_text_centered(c, r.x, r.y, r.w, r.h, UI_FONT_24, label, WHITE);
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
        ui_text_centered(c, 8, 60, 304, 36, UI_FONT_24, v->name ? v->name : "", WHITE);
        ui_text_centered(c, 8, 102, 304, 36, UI_FONT_24, v->address ? v->address : "", WHITE);
        ui_text_centered(c, 8, 146, 304, 30, UI_FONT_16, "Compara la huella", MUTED);
        if (v->fingerprint && strlen(v->fingerprint) == 96) {
            for (int row = 0; row < 4; row++) {
                char line[30];
                for (int group = 0; group < 6; group++) {
                    memcpy(line + group * 5, v->fingerprint + (row * 6 + group) * 4, 4);
                    line[group * 5 + 4] = group == 5 ? 0 : ' ';
                }
                ui_text_centered(c, 8, 180 + row * 25, 304, 24, UI_FONT_16, line, WHITE);
            }
        }
    } else if (v->screen == PAIR_BOUND) {
        ui_text_centered(c, 8, 100, 304, 56, UI_FONT_24, v->node_id ? v->node_id : "", WHITE);
    } else if (v->screen == PAIR_ERROR) {
        ui_text_centered(c, 8, 100, 304, 56, UI_FONT_16,
                         v->error ? v->error : "Inténtalo de nuevo", WHITE);
        button(c, pair_view_retry_rect(), "Reintentar");
    }
    button(c, (wifi_rect){20, 400, 280, 56}, "Cambiar wifi");
}
