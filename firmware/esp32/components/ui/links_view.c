#include "ui/links_view.h"
#include "ui/comic_draw.h"
#include "ui/qr_view.h"
#include <stdio.h>

/* qr_view owns a single global cache, so its lifetime is global too. */
static int qr_live;
static void clear_qr(void)
{
    if (qr_live) { qr_view_wipe(); qr_live = 0; }
}

void links_qr_rect(int *x, int *y, int *w, int *h)
{
    if (x) *x = 16;
    if (y) *y = 74;
    if (w) *w = 288;
    if (h) *h = 288;
}

static void draw_button(ui_canvas *c, const comic_theme *t, const links_view *v,
                        links_hit hit, const char *label)
{
    int x, y, w, h;
    if (!links_button_rect(v, hit, &x, &y, &w, &h)) return;
    comic_button_style style = hit == LINKS_HIT_CANCEL ||
        (hit == LINKS_HIT_BACK && v->screen == LINKS_FAILED) ? COMIC_BUTTON_PAPER : COMIC_BUTTON;
    comic_button(c, t, x, y, w - 3, h - 3, label, style, v->pressed == hit);
    if (hit == LINKS_HIT_BACK && (v->screen == LINKS_HOME || v->screen == LINKS_QR))
        comic_icon_draw(c, x + 12, y + 10, &comic_icon_back, t->ink);
}

static const char *target_title(unsigned target)
{
    return target == LINKS_TARGET_NOVA ? "Desvincular Nova" :
        target == LINKS_TARGET_TAILSCALE ? "Desvincular Tailscale" : "Desvincular completo";
}

static void message_box(ui_canvas *c, const comic_theme *t, const char *text, int height)
{
    const comic_font *font = &comic_font_title;
    int lines = comic_text_lines(font, text, 250, NULL, 0);
    if (lines > 5) { font = &comic_font_body; lines = comic_text_lines(font, text, 250, NULL, 0); }
    int h = lines * font->line_height + 32;
    int y = 66 + (height - h) / 2;
    ui_rect(c, 19, y + 4, 286, h, t->ink);
    ui_rect(c, 15, y, 286, h, t->ink);
    ui_rect(c, 18, y + 3, 280, h - 6, t->paper);
    comic_text_box(c, 33, y + 16, 250, lines, font, text, t->ink);
}

void links_view_draw(ui_canvas *c, const links_view *v, int gentleman)
{
    if (!c || !c->pixels || !v) return;
    if (v->screen != LINKS_QR || !v->login_url || !*v->login_url ||
        v->tailscale == SETTINGS_TAILSCALE_CONNECTED) clear_qr();
    const comic_theme *t = gentleman ? &comic_theme_gentle : &comic_theme_hood;
    ui_rect(c, 0, 0, 320, 480, t->ink);
    ui_rect(c, 5, 5, 310, 470, t->paper);
    const char *title = v->screen == LINKS_HOME ? "VÍNCULOS" :
        v->screen == LINKS_QR ? "TAILSCALE" :
        v->screen == LINKS_CONFIRM ? target_title(v->targets) :
        v->screen == LINKS_BUSY ? "Desvinculando…" :
        v->screen == LINKS_FAILED ? "No se ha podido" : "Hecho";
    int title_w = (v->screen == LINKS_HOME || v->screen == LINKS_QR) ? 224 : 288;
    const comic_font *font = comic_text_width(&comic_font_title, title) <= title_w ?
        &comic_font_title : &comic_font_body;
    comic_text(c, 17, 25, title_w, font, title, t->ink);
    ui_rect(c, 17, 64, 286, 2, t->dot);
    if (v->screen == LINKS_HOME) {
        comic_text(c, 18, 83, 284, &comic_font_title, "Nova", t->ink);
        comic_text(c, 18, 111, 284, &comic_font_body,
                   v->nova_linked ? "Vinculada" : "Sin vincular", t->ink);
        draw_button(c, t, v, LINKS_HIT_NOVA, "Desvincular");
        ui_rect(c, 17, 207, 286, 2, t->dot);
        comic_text(c, 18, 224, 284, &comic_font_title, "Tailscale", t->ink);
        const char *states[] = {"No disponible", "Sin conexión", "Conectando…",
                                "Pendiente de aprobar", "Conectado"};
        unsigned state = (unsigned)v->tailscale;
        const char *text = state < 5 ? states[state] : states[0];
        char line[96];
        if (v->tailscale == SETTINGS_TAILSCALE_CONNECTED && v->tailscale_ip && *v->tailscale_ip) {
            snprintf(line, sizeof(line), "Conectado · %s", v->tailscale_ip);
            text = line;
        }
        font = comic_text_width(&comic_font_body, text) <= 284 ? &comic_font_body : &comic_font_label;
        comic_text(c, 18, 252, 284, font, text, t->ink);
        draw_button(c, t, v, LINKS_HIT_TAILSCALE, "Desvincular");
        draw_button(c, t, v, LINKS_HIT_QR, "Ver QR");
        draw_button(c, t, v, LINKS_HIT_ALL, "Desvincular completo");
        draw_button(c, t, v, LINKS_HIT_BACK, "");
    } else if (v->screen == LINKS_QR) {
        if (v->tailscale == SETTINGS_TAILSCALE_CONNECTED) {
            comic_text_center(c, 20, 140, 280, &comic_font_title, "Conectada", t->ink);
            comic_text_center(c, 20, 177, 280, &comic_font_body,
                              v->tailscale_ip ? v->tailscale_ip : "", t->ink);
            draw_button(c, t, v, LINKS_HIT_CONTINUE, "Continuar");
        } else if (v->login_url && *v->login_url) {
            int x, y, w, h;
            links_qr_rect(&x, &y, &w, &h);
            if (qr_view_draw(c, x, y, w, h, v->login_url)) {
                qr_live = 1;
                comic_text_box(c, 20, 374, 280, 2, &comic_font_body,
                               "Escanéalo con el móvil y aprueba la placa.", t->ink);
            } else {
                clear_qr();
                comic_text_box(c, 35, 200, 250, 3, &comic_font_body,
                               "No se ha podido crear el código.", t->ink);
            }
        } else {
            comic_text_center(c, 20, 200, 280, &comic_font_body, "Preparando el código…", t->ink);
        }
        draw_button(c, t, v, LINKS_HIT_BACK, "");
    } else if (v->screen == LINKS_CONFIRM) {
        const char *text = v->targets == LINKS_TARGET_NOVA ?
            "Nova dejará de funcionar en esta placa hasta que la vincules otra vez desde el servidor." :
            v->targets == LINKS_TARGET_TAILSCALE ?
            "No funcionará fuera de casa hasta que apruebes la placa otra vez con el QR." :
            "Se quitarán Nova y Tailscale. Tus redes wifi se conservan.";
        message_box(c, t, text, 274);
        draw_button(c, t, v, LINKS_HIT_CANCEL, "Cancelar");
        draw_button(c, t, v, LINKS_HIT_CONFIRM, "Desvincular");
    } else if (v->screen == LINKS_FAILED) {
        const char *text = v->failed == LINKS_TARGET_NOVA ? "No se ha podido desvincular Nova." :
            v->failed == LINKS_TARGET_TAILSCALE ? "No se ha podido desvincular Tailscale." :
            "No se ha podido desvincular Nova ni Tailscale.";
        message_box(c, t, text, v->done ? 210 : 274);
        if (v->done == LINKS_TARGET_NOVA || v->done == LINKS_TARGET_TAILSCALE)
            comic_text_box(c, 20, 286, 280, 2, &comic_font_body,
                v->done == LINKS_TARGET_NOVA ? "Nova desvinculada." : "Tailscale desvinculado.", t->ink);
        draw_button(c, t, v, LINKS_HIT_BACK, "Volver");
        draw_button(c, t, v, LINKS_HIT_RETRY, "Reintentar");
    } else if (v->screen == LINKS_DONE) {
        const char *text = v->done == LINKS_TARGET_NOVA ? "Nova desvinculada." :
            v->done == LINKS_TARGET_TAILSCALE ? "Tailscale desvinculado." :
            "Nova y Tailscale desvinculados.";
        comic_text_box(c, 20, 92, 280, 2, &comic_font_title, text, t->ink);
        int y = 92 + comic_text_lines(&comic_font_title, text, 280, NULL, 0) *
            comic_font_title.line_height + 24;
        if (v->done & LINKS_TARGET_NOVA) {
            const char *nova = "Quita la placa antigua en Nova.";
            comic_text_box(c, 20, y, 280, 3, &comic_font_body, nova, t->ink);
            y += comic_text_lines(&comic_font_body, nova, 280, NULL, 0) * comic_font_body.line_height + 24;
        }
        if (v->done & LINKS_TARGET_TAILSCALE)
            comic_text_box(c, 20, y, 280, 3, &comic_font_body,
                           "Quita nova-terminal antigua en tu cuenta de Tailscale.", t->ink);
        draw_button(c, t, v, LINKS_HIT_CONTINUE, "Continuar");
    }
}

void links_open(links_view *v)
{
    clear_qr();
    v->screen = LINKS_HOME;
    v->targets = v->failed = v->done = 0;
    v->pressed = LINKS_HIT_NONE;
}

int links_button_rect(const links_view *v, links_hit hit, int *x, int *y, int *w, int *h)
{
    int a = 0, b = 0, c = 0, d = 48;
    switch (v->screen) {
    case LINKS_HOME:
        if (hit == LINKS_HIT_BACK) { a = 254; b = 12; c = 50; }
        else if (hit == LINKS_HIT_NOVA && v->nova_linked) { a = 155; b = 140; c = 149; }
        else if (hit == LINKS_HIT_TAILSCALE && v->tailscale_identity) {
            a = 155; b = 280; c = 149;
        } else if (hit == LINKS_HIT_QR &&
                   v->tailscale != SETTINGS_TAILSCALE_UNAVAILABLE &&
                   (v->tailscale == SETTINGS_TAILSCALE_LOGIN || !v->tailscale_identity)) {
            a = 16; b = 280; c = 130;
        } else if (hit == LINKS_HIT_ALL && (v->nova_linked || v->tailscale_identity)) {
            a = 16; b = 410; c = 288;
        }
        break;
    case LINKS_QR:
        if (hit == LINKS_HIT_BACK) { a = 254; b = 12; c = 50; }
        else if (hit == LINKS_HIT_CONTINUE && v->tailscale == SETTINGS_TAILSCALE_CONNECTED) {
            a = 16; b = 410; c = 288;
        }
        break;
    case LINKS_CONFIRM:
        if (hit == LINKS_HIT_CANCEL) { a = 16; b = 340; c = 140; }
        else if (hit == LINKS_HIT_CONFIRM) { a = 164; b = 340; c = 140; }
        break;
    case LINKS_FAILED:
        if (hit == LINKS_HIT_BACK) { a = 16; b = 340; c = 140; }
        else if (hit == LINKS_HIT_RETRY) { a = 164; b = 340; c = 140; }
        break;
    case LINKS_DONE:
        if (hit == LINKS_HIT_CONTINUE) { a = 16; b = 410; c = 288; }
        break;
    case LINKS_BUSY:
        break;
    }
    if (!c) return 0;
    if (x) *x = a;
    if (y) *y = b;
    if (w) *w = c;
    if (h) *h = d;
    return 1;
}

static links_hit hit_at(const links_view *v, int x, int y)
{
    for (int i = LINKS_HIT_BACK; i <= LINKS_HIT_CONTINUE; i++) {
        int a, b, w, h;
        if (links_button_rect(v, (links_hit)i, &a, &b, &w, &h) &&
            x >= a && x < a + w && y >= b && y < b + h) return (links_hit)i;
    }
    return LINKS_HIT_NONE;
}

void links_update(links_view *v)
{
    if (v->screen != LINKS_QR || !v->login_url || !*v->login_url ||
        v->tailscale == SETTINGS_TAILSCALE_CONNECTED) clear_qr();
    if (!links_button_rect(v, v->pressed, 0, 0, 0, 0)) v->pressed = LINKS_HIT_NONE;
}

links_action links_touch(links_view *v, int down, int x, int y)
{
    links_action action = {LINKS_ACT_NONE, 0};
    links_update(v);
    links_hit hit = hit_at(v, x, y);
    if (down) { v->pressed = hit; return action; }
    links_hit pressed = v->pressed;
    v->pressed = LINKS_HIT_NONE;
    if (pressed == LINKS_HIT_NONE || pressed != hit) return action;
    if (v->screen == LINKS_HOME) {
        if (hit == LINKS_HIT_BACK) action.kind = LINKS_ACT_CLOSE;
        else if (hit == LINKS_HIT_QR) v->screen = LINKS_QR;
        else {
            v->targets = hit == LINKS_HIT_NOVA ? LINKS_TARGET_NOVA :
                hit == LINKS_HIT_TAILSCALE ? LINKS_TARGET_TAILSCALE :
                (v->nova_linked ? LINKS_TARGET_NOVA : 0) |
                (v->tailscale_identity ? LINKS_TARGET_TAILSCALE : 0);
            v->done = v->failed = 0;
            v->screen = LINKS_CONFIRM;
        }
    } else if (v->screen == LINKS_QR) {
        clear_qr();
        v->screen = LINKS_HOME;
    } else if (v->screen == LINKS_CONFIRM) {
        if (hit == LINKS_HIT_CANCEL) v->screen = LINKS_HOME;
        else { v->screen = LINKS_BUSY; action = (links_action){LINKS_ACT_RESET, v->targets}; }
    } else if (v->screen == LINKS_FAILED) {
        if (hit == LINKS_HIT_BACK) v->screen = LINKS_HOME;
        else {
            v->targets = v->failed;
            v->screen = LINKS_BUSY;
            action = (links_action){LINKS_ACT_RESET, v->targets};
        }
    } else if (v->screen == LINKS_DONE) {
        if (v->done == LINKS_TARGET_TAILSCALE) v->screen = LINKS_QR;
        else action.kind = LINKS_ACT_CLOSE;
    }
    return action;
}

void links_result(links_view *v, unsigned succeeded)
{
    if (v->screen != LINKS_BUSY) return;
    v->done |= succeeded & v->targets;
    v->failed = v->targets & ~succeeded;
    v->screen = v->failed ? LINKS_FAILED : LINKS_DONE;
    v->pressed = LINKS_HIT_NONE;
}
