#include "ui/comic_view.h"
#include "ui/comic_draw.h"

#include <stdio.h>

#define RGB(r, g, b) ((uint16_t)((((r) >> 3) << 11) | (((g) >> 2) << 5) | ((b) >> 3)))

typedef struct {
    const char *tag;
    const char *title;
    const char *body;
    const char *button;
} screen_text;

static const screen_text texts[] = {
    {"NOVA · EN CASA", "10:24", "Lunes, 18 de marzo", "Hablar"},
    {"ESCUCHANDO", "Te escucho", "«Enciende las luces de casa»", "Cancelar"},
    {"", "···", "Pensando", "Cancelar"},
    {"HABLANDO", "Hoy hace buen día", "Habrá sol y 22 grados.", "Parar"},
    {"SEGUIMIENTO", "Te sigo escuchando", "Puedes continuar.", "Cancelar"},
    {"AVISO HABLADO", "¡Un recordatorio!", "Añade leche a la lista de la compra.", "Parar"},
    {"ESPERANDO APROBACIÓN", "Esperando aprobación",
     "Necesito que lo aprueben en el móvil o en el PC.", "Cancelar"},
    {"MICRÓFONO SILENCIADO", "Micrófono apagado", "Actívalo para hablar.", "Activar micrófono"},
    {"SIN CONEXIÓN", "Sin conexión", "Estoy intentando volver.", "Revisar Wi-Fi"},
    {"ERROR", "Algo ha fallado", "No pude iniciar el micrófono. Inténtalo de nuevo.",
     "Hablar"},
    {"", "02:16", "", ""}
};

/* The talk image replaces, rather than overlays, its entire rectangle. */
static void talking_avatar(ui_canvas *c, const comic_image *base, const comic_image *patch)
{
    for (unsigned row = 0; row < base->h; row++) {
        int y = base->y + (int)row;
        int left = base->x;
        int right = left + base->w;
        int cut_left = patch->x;
        int cut_right = patch->x + patch->w;
        if (y < patch->y || y >= patch->y + patch->h) {
            cut_left = right;
            cut_right = right;
        }
        if (cut_left < left) {
            cut_left = left;
        }
        if (cut_left > right) {
            cut_left = right;
        }
        if (cut_right < left) {
            cut_right = left;
        }
        if (cut_right > right) {
            cut_right = right;
        }
        int starts[2] = {left, cut_right};
        int ends[2] = {cut_left, right};
        for (int part = 0; part < 2; part++) {
            if (ends[part] > starts[part]) {
                unsigned offset = row * base->w + (unsigned)(starts[part] - left);
                comic_image line = {(uint16_t)(ends[part] - starts[part]), 1,
                                    (int16_t)starts[part], (int16_t)y,
                                    base->rgb + offset, base->alpha + offset};
                comic_sprite(c, 55, 164, &line, COMIC_NORMAL);
            }
        }
    }
    comic_sprite(c, 55, 164, patch, COMIC_NORMAL);
}

static void avatar(ui_canvas *c, const comic_view *v)
{
    const comic_image *rest = v->gentleman ? &comic_gentle_rest : &comic_hood_rest;
    const comic_image *image = rest;
    comic_effect effect = COMIC_NORMAL;
    if (v->screen == COMIC_LISTENING || v->screen == COMIC_FOLLOW_UP) {
        image = v->gentleman ? &comic_gentle_listen : &comic_hood_listen;
    } else if (v->screen == COMIC_THINKING) {
        image = v->gentleman ? &comic_gentle_think0 : &comic_hood_think0;
    } else if (v->screen == COMIC_OFFLINE) {
        effect = COMIC_GREY;
    } else if (v->screen == COMIC_NIGHT) {
        effect = COMIC_DIM;
    }
    if (v->screen == COMIC_SPEAKING || v->screen == COMIC_NOTICE) {
        const comic_image *patch = v->gentleman ? &comic_gentle_talk1 : &comic_hood_talk1;
        talking_avatar(c, rest, patch);
        if (v->gentleman) {
            ui_round_rect(c, 143, 306, 34, 22, 7, RGB(6, 4, 7));
            ui_round_rect(c, 146, 308, 28, 16, 5, RGB(255, 249, 232));
        }
    } else {
        comic_sprite(c, 55, 164, image, effect);
    }
}

static void footer(ui_canvas *c, const comic_view *v, const comic_theme *t,
                   const screen_text *s)
{
    char volume[24];
    unsigned n = v->volume > 100 ? 100 : v->volume;
    snprintf(volume, sizeof(volume), "Vol %u %%", n);
    ui_rect(c, 0, 376, 320, 104, t->ink);
    ui_rect(c, 0, 376, 320, 4, RGB(8, 5, 11));
    comic_button_style style = v->screen == COMIC_APPROVAL ? COMIC_BUTTON_PAPER : COMIC_BUTTON;
    comic_button(c, t, 12, 382, 296, 50, s->button, style, v->pressed);
    comic_icon_draw(c, 15, 443, &comic_icon_speaker, t->paper);
    comic_text(c, 40, 443, 125, &comic_font_body, volume, t->paper);
    int is_muted = v->muted || v->screen == COMIC_MUTED;
    const char *mute = is_muted ? "Activar" : "Silenciar";
    comic_icon_draw(c, 210, 443, is_muted ? &comic_icon_mic_off : &comic_icon_mic, t->paper);
    comic_text(c, 234, 443, 85, &comic_font_body, mute, t->paper);
}

void comic_view_draw(ui_canvas *c, const comic_view *v, uint64_t now_ms)
{
    (void)now_ms;
    if (!c || !c->pixels || !v || v->screen < COMIC_IDLE || v->screen > COMIC_NIGHT) {
        return;
    }
    const comic_theme *t = v->gentleman ? &comic_theme_gentle : &comic_theme_hood;
    const screen_text *s = &texts[v->screen];
    const char *title = v->title ? v->title : s->title;
    const char *body = v->body ? v->body : s->body;
    if (v->screen == COMIC_NIGHT) {
        ui_rect(c, 0, 0, 320, 480, RGB(23, 21, 30));
        avatar(c, v);
        comic_text_center(c, 15, 65, 290, &comic_font_clock,
                          v->time ? v->time : title, RGB(92, 88, 83));
        return;
    }
    comic_background(c, t, 0, 480);
    comic_stripes(c, t, 345, 376);
    avatar(c, v);
    if (v->screen == COMIC_IDLE) {
        comic_sparkle(c, t->paper, 257, 220, 11);
    }
    if (v->screen == COMIC_LISTENING || v->screen == COMIC_FOLLOW_UP) {
        comic_arcs(c, t->accent, 47, 225, 1, 0);
        comic_arcs(c, t->accent, 273, 225, 0, 0);
    }
    ui_rect(c, 0, 0, 320, 48, RGB(22, 15, 32));
    ui_rect(c, 0, 45, 320, 3, RGB(8, 5, 11));
    comic_sparkle(c, t->accent, 14, 23, 6);
    comic_text(c, 31, 12, 100, &comic_font_body, "NOVA", t->accent);
    comic_icon_draw(c, 273, 12, &comic_icon_gear, t->paper);
    int bubble_y = (v->muted || v->screen == COMIC_MUTED) ? 92 : 56;
    int bubble_h = v->screen == COMIC_IDLE ? 128 : 112;
    if (v->screen == COMIC_MUTED || v->muted) {
        ui_rect(c, 15, 50, 165, 30, t->ink);
        ui_rect(c, 18, 53, 159, 24, t->warning);
        comic_icon_draw(c, 19, 53, &comic_icon_mic_off, t->ink);
        comic_text(c, 44, 54, 132, &comic_font_label, "Micrófono silenciado", t->ink);
    }
    if (v->screen == COMIC_THINKING) {
        comic_cloud(c, t, 55, 61, 190, 80);
        ui_round_rect(c, 232, 168, 9, 9, 4, t->ink);
        ui_round_rect(c, 234, 170, 5, 5, 2, t->paper);
        comic_text_center(c, 60, 67, 180, &comic_font_title, "···", t->ink);
        comic_text_center(c, 60, 104, 180, &comic_font_body, body, t->ink);
    } else if (v->screen == COMIC_ERROR) {
        comic_burst(c, t, 15, bubble_y, 290, 120);
        comic_text(c, 31, 83, 35, &comic_font_title, "!", t->ink);
        comic_text(c, 64, 76, 220, &comic_font_label, s->tag, t->ink);
        comic_text_box(c, 64, 91, 225, 1, &comic_font_title, title, t->ink);
        comic_text_box(c, 64, 113, 225, 3, &comic_font_body, body, t->ink);
    } else {
        comic_bubble(c, t, 15, bubble_y, 290, bubble_h, 183,
                     v->screen == COMIC_APPROVAL);
        comic_text(c, 30, bubble_y + 15, 260, &comic_font_label, s->tag, t->ink);
        if (v->screen == COMIC_IDLE) {
            comic_text(c, 30, bubble_y + 19, 270, &comic_font_clock,
                       v->time ? v->time : title, t->ink);
            comic_text(c, 30, bubble_y + 96, 270, &comic_font_body,
                       v->date ? v->date : body, t->ink);
        } else {
            int width = 260;
            if (v->screen == COMIC_LISTENING || v->screen == COMIC_FOLLOW_UP) {
                width = 195;
            }
            int lines = comic_text_box(c, 30, bubble_y + 31, width, 2,
                                       &comic_font_title, title, t->ink);
            comic_text_box(c, 30, bubble_y + 31 + lines * comic_font_title.line_height,
                           width, 2, &comic_font_body, body, t->ink);
            if (v->screen == COMIC_LISTENING || v->screen == COMIC_FOLLOW_UP) {
                comic_meter(c, t->ink, 229, bubble_y + 97, v->level);
            }
        }
    }
    if (v->screen == COMIC_APPROVAL) {
        ui_rect(c, 246, 224, 46, 65, t->paper);
        comic_icon_draw(c, 257, 244, &comic_icon_phone, t->ink);
    }
    footer(c, v, t, s);
}
