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
    {"NOVA · EN CASA", "--:--", "", "Hablar"},
    {"ESCUCHANDO", "Te escucho", "Habla cuando quieras.", "Cancelar"},
    {"", "···", "Pensando", "Cancelar"},
    {"HABLANDO", "", "···", "Parar"},
    {"SEGUIMIENTO", "Te sigo escuchando", "Puedes continuar.", "Cancelar"},
    {"AVISO", "", "···", "Parar"},
    {"ESPERANDO APROBACIÓN", "Esperando aprobación",
     "Necesito que lo aprueben en el móvil o en el PC.", "Cancelar"},
    {"MICRÓFONO SILENCIADO", "Micrófono apagado", "Actívalo para hablar.", "Activar micrófono"},
    {"SIN CONEXIÓN", "Sin conexión", "Estoy intentando volver.", "Revisar Wi-Fi"},
    {"ERROR", "Algo ha fallado", "Inténtalo de nuevo.", "Hablar"},
    {"", "--:--", "", ""}
};

static int long_reply(const comic_view *v)
{
    if (!v || !v->body || (v->screen != COMIC_SPEAKING && v->screen != COMIC_NOTICE)) {
        return 0;
    }
    return comic_text_page(&comic_font_body, v->body, 260, 3, 0, NULL, NULL) > 1;
}

int comic_view_pages(const comic_view *v)
{
    if (!long_reply(v)) {
        return 1;
    }
    int pages = comic_text_page(&comic_font_body, v->body, 260, 3, 0, NULL, NULL);
    return pages > 0 ? pages : 1;
}

comic_hit comic_view_hit(const comic_view *v, int x, int y)
{
    if (!v || v->screen < COMIC_IDLE || v->screen > COMIC_NIGHT ||
        x < 0 || x >= 320 || y < 0 || y >= 480) {
        return COMIC_HIT_NONE;
    }
    if (v->screen == COMIC_NIGHT) {
        return COMIC_HIT_ACTION;
    }
    if (y < 48 && x >= 272) {
        return COMIC_HIT_SETTINGS;
    }
    if (y >= 432) {
        return x < 160 ? COMIC_HIT_VOLUME : COMIC_HIT_MUTE;
    }
    if (y >= 380) {
        return COMIC_HIT_ACTION;
    }
    int top = (v->muted || v->screen == COMIC_MUTED) ? 92 : 56;
    if (comic_view_pages(v) > 1) {
        int bubble = x >= 15 && x < 305 && y >= top && y < top + 112;
        int sticker = x >= 253 && x < 301 && y >= top + 89 && y < top + 137;
        if (bubble || sticker) {
            return COMIC_HIT_PAGE;
        }
    }
    return COMIC_HIT_NONE;
}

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

static unsigned pose(const comic_view *v, uint64_t now_ms)
{
    if (v->screen == COMIC_THINKING) {
        return (unsigned)((now_ms % 1400) * 3 / 1400);
    }
    if (v->screen == COMIC_SPEAKING || v->screen == COMIC_NOTICE) {
        return (unsigned)((now_ms / 200) % 3);
    }
    if (v->screen == COMIC_LISTENING || v->screen == COMIC_FOLLOW_UP) {
        return (unsigned)((now_ms / 250) % 3);
    }
    if (v->screen == COMIC_IDLE) {
        return (unsigned)((now_ms / 1500) % 2);
    }
    return 0;
}

static void avatar(ui_canvas *c, const comic_view *v, uint64_t now_ms)
{
    const comic_image *rest = v->gentleman ? &comic_gentle_rest : &comic_hood_rest;
    const comic_image *image = rest;
    comic_effect effect = COMIC_NORMAL;
    if (v->screen == COMIC_LISTENING || v->screen == COMIC_FOLLOW_UP) {
        image = v->gentleman ? &comic_gentle_listen : &comic_hood_listen;
    } else if (v->screen == COMIC_THINKING) {
        const comic_image *hood[] = {&comic_hood_think0, &comic_hood_think1,
                                     &comic_hood_think2};
        const comic_image *gentle[] = {&comic_gentle_think0, &comic_gentle_think1,
                                       &comic_gentle_think2};
        image = v->gentleman ? gentle[pose(v, now_ms)] : hood[pose(v, now_ms)];
    } else if (v->screen == COMIC_OFFLINE) {
        effect = COMIC_GREY;
    } else if (v->screen == COMIC_NIGHT) {
        effect = COMIC_DIM;
    }
    unsigned frame = pose(v, now_ms);
    if ((v->screen == COMIC_SPEAKING || v->screen == COMIC_NOTICE) && frame) {
        const comic_image *patch;
        if (v->gentleman) {
            patch = frame == 1 ? &comic_gentle_talk1 : &comic_gentle_talk2;
        } else {
            patch = frame == 1 ? &comic_hood_talk1 : &comic_hood_talk2;
        }
        talking_avatar(c, rest, patch);
        if (v->gentleman) {
            ui_round_rect(c, 147, 299, 26, 13, 6, RGB(6, 4, 7));
            ui_round_rect(c, 150, 301, 20, 8, 4, RGB(48, 12, 28));
        } else {
            ui_round_rect(c, 149, 270, 22, 9, 4, RGB(22, 15, 32));
            ui_rect(c, 152, 271, 16, 2, RGB(238, 210, 190));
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
    if (!c || !c->pixels || !v || v->screen < COMIC_IDLE || v->screen > COMIC_NIGHT) {
        return;
    }
    const comic_theme *t = v->gentleman ? &comic_theme_gentle : &comic_theme_hood;
    const screen_text *s = &texts[v->screen];
    const char *title = v->title ? v->title : s->title;
    const char *body = v->body ? v->body : s->body;
    if ((v->screen == COMIC_SPEAKING || v->screen == COMIC_NOTICE) && !*body) {
        body = s->body;
    }
    if (v->screen == COMIC_NIGHT) {
        ui_rect(c, 0, 0, 320, 480, RGB(24, 24, 24));
        avatar(c, v, now_ms);
        comic_text_center(c, 15, 65, 290, &comic_font_clock,
                          v->time ? v->time : title, RGB(92, 88, 83));
        return;
    }
    comic_background(c, t, 0, 480);
    comic_stripes(c, t, 345, 376);
    avatar(c, v, now_ms);
    if (v->screen == COMIC_IDLE && pose(v, now_ms) == 0) {
        comic_sparkle(c, t->paper, 257, 220, 11);
    }
    if (v->screen == COMIC_LISTENING || v->screen == COMIC_FOLLOW_UP) {
        comic_arcs(c, t->accent, 47, 225, 1, pose(v, now_ms));
        comic_arcs(c, t->accent, 273, 225, 0, pose(v, now_ms));
    }
    ui_rect(c, 0, 0, 320, 48, t->ink);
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
        const char *dots[] = {"·", "··", "···"};
        comic_text_center(c, 60, 67, 180, &comic_font_title, dots[pose(v, now_ms)], t->ink);
        comic_text_center(c, 60, 104, 180, &comic_font_body, body, t->ink);
    } else if (v->screen == COMIC_ERROR) {
        comic_burst(c, t, 15, bubble_y, 290, 132);
        comic_text(c, 31, bubble_y + 27, 35, &comic_font_title, "!", t->ink);
        comic_text(c, 64, bubble_y + 16, 220, &comic_font_label, s->tag, t->ink);
        comic_text_box(c, 64, bubble_y + 31, 225, 1, &comic_font_title, title, t->ink);
        comic_text_box(c, 64, bubble_y + 57, 225, 3, &comic_font_body, body, t->ink);
    } else {
        comic_bubble(c, t, 15, bubble_y, 290, bubble_h, 183,
                     v->screen == COMIC_APPROVAL);
        int pages = comic_view_pages(v);
        if (v->screen == COMIC_SPEAKING || v->screen == COMIC_NOTICE) {
            comic_text(c, 30, bubble_y + 15, 260, &comic_font_label, s->tag, t->ink);
            unsigned selected = v->page < 0 ? 0u : (unsigned)v->page;
            int page = (int)(((uint64_t)(selected % (unsigned)pages) +
                              (now_ms / 6000) % (unsigned)pages) % (unsigned)pages);
            comic_text_page_draw(c, 30, bubble_y + 31, 260, 3, &comic_font_body,
                                 body, page, t->ink);
            if (pages > 1) {
                char label[32];
                snprintf(label, sizeof(label), "%d/%d ›", page + 1, pages);
                ui_rect(c, 253, bubble_y + 89, 48, 48, t->ink);
                ui_rect(c, 255, bubble_y + 91, 44, 44, t->accent);
                comic_text_center(c, 255, bubble_y + 102, 44, &comic_font_label, label, t->ink);
            }
        } else {
            comic_text(c, 30, bubble_y + 15, 260, &comic_font_label, s->tag, t->ink);
        }
        if (v->screen == COMIC_SPEAKING || v->screen == COMIC_NOTICE) {
            /* Reply text was drawn above. */
        } else if (v->screen == COMIC_IDLE) {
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
        ui_rect(c, 249, 227, 46, 65, t->ink);
        ui_rect(c, 246, 224, 46, 65, t->ink);
        ui_rect(c, 250, 228, 38, 57, t->paper);
        ui_rect(c, 259, 236, 20, 40, t->ink);
        ui_rect(c, 262, 239, 14, 33, t->paper);
        ui_rect(c, 267, 273, 4, 2, t->paper);
    }
    footer(c, v, t, s);
}

int comic_view_animate(ui_canvas *c, const comic_view *v, uint64_t before_ms, uint64_t now_ms)
{
    if (!c || !c->pixels || !v || v->screen < COMIC_IDLE || v->screen > COMIC_NIGHT) {
        return 0;
    }
    int pose_changed = pose(v, before_ms) != pose(v, now_ms);
    int pages = comic_view_pages(v);
    int page_changed = pages > 1 && (before_ms / 6000) % (unsigned)pages !=
                                     (now_ms / 6000) % (unsigned)pages;
    if (!pose_changed && !page_changed) {
        return 0;
    }
    int left = 40;
    int right = 280;
    int top = 248;
    int bottom = 352;
    if (v->screen == COMIC_IDLE) {
        left = 244;
        right = 272;
        top = 208;
        bottom = 236;
    } else if (v->screen == COMIC_THINKING) {
        left = 0;
        right = 320;
        top = 48;
        bottom = 376;
    } else if (v->screen == COMIC_LISTENING || v->screen == COMIC_FOLLOW_UP) {
        left = 0;
        right = 320;
        top = 200;
        bottom = 252;
    } else if (page_changed) {
        left = 0;
        right = 320;
        top = 52;
        if (!pose_changed) {
            bottom = 236;
        }
    }
    int old_left = c->clip_left;
    int old_right = c->clip_right;
    int old_top = c->clip_top;
    int old_bottom = c->clip_bottom;
    if (left > c->clip_left) {
        c->clip_left = left;
    }
    if (right < c->clip_right) {
        c->clip_right = right;
    }
    if (top > c->clip_top) {
        c->clip_top = top;
    }
    if (bottom < c->clip_bottom) {
        c->clip_bottom = bottom;
    }
    int visible = c->clip_left < c->clip_right && c->clip_top < c->clip_bottom;
    if (visible) {
        comic_view_draw(c, v, now_ms);
    }
    c->clip_left = old_left;
    c->clip_right = old_right;
    c->clip_top = old_top;
    c->clip_bottom = old_bottom;
    return visible;
}
