#ifndef UI_PAIR_VIEW_H
#define UI_PAIR_VIEW_H
#include "ui/draw.h"
#include "ui/wifi_setup.h"
typedef enum { PAIR_PREPARING, PAIR_READY, PAIR_ACTIVE, PAIR_BOUND, PAIR_ERROR } pair_screen;
typedef struct {
    pair_screen screen;
    const char *name;
    const char *address;
    const char *fingerprint;
    const char *node_id;
    const char *error;
} pair_view;
void pair_view_draw(ui_canvas *canvas, const pair_view *view);
wifi_rect pair_view_retry_rect(void);
int pair_view_retry_hit(int x, int y);
#endif
