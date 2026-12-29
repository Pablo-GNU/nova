#include "ui/links_view.h"

void links_open(links_view *v)
{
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
        if (hit == LINKS_HIT_CANCEL) { a = 16; b = 380; c = 140; }
        else if (hit == LINKS_HIT_CONFIRM) { a = 164; b = 380; c = 140; }
        break;
    case LINKS_FAILED:
        if (hit == LINKS_HIT_BACK) { a = 16; b = 380; c = 140; }
        else if (hit == LINKS_HIT_RETRY) { a = 164; b = 380; c = 140; }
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
