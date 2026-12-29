#ifndef UI_LINKS_VIEW_H
#define UI_LINKS_VIEW_H

#include "ui/settings_view.h"

typedef enum { LINKS_HOME, LINKS_QR, LINKS_CONFIRM, LINKS_BUSY, LINKS_FAILED, LINKS_DONE } links_screen;
typedef enum { LINKS_TARGET_NOVA = 1, LINKS_TARGET_TAILSCALE = 2, LINKS_TARGET_ALL = 3 } links_target;
typedef enum { LINKS_HIT_NONE, LINKS_HIT_BACK, LINKS_HIT_NOVA, LINKS_HIT_TAILSCALE, LINKS_HIT_QR, LINKS_HIT_ALL,
               LINKS_HIT_CANCEL, LINKS_HIT_CONFIRM, LINKS_HIT_RETRY, LINKS_HIT_CONTINUE } links_hit;
typedef enum { LINKS_ACT_NONE, LINKS_ACT_CLOSE, LINKS_ACT_RESET } links_action_kind;
typedef struct { links_action_kind kind; unsigned targets; } links_action;
typedef struct {
    links_screen screen;
    unsigned targets;
    unsigned failed;
    unsigned done;
    links_hit pressed;
    int nova_linked; settings_tailscale tailscale; int tailscale_identity;
    const char *tailscale_ip; const char *login_url;
} links_view;
void links_open(links_view *v);
int links_button_rect(const links_view *v, links_hit hit, int *x, int *y, int *w, int *h);
links_action links_touch(links_view *v, int down, int x, int y);
void links_result(links_view *v, unsigned succeeded);
void links_update(links_view *v);
void links_qr_rect(int *x, int *y, int *w, int *h);
void links_view_draw(ui_canvas *c, const links_view *v, int gentleman);
#endif
