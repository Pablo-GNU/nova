#ifndef UI_PAIR_VIEW_H
#define UI_PAIR_VIEW_H
#include "ui/draw.h"
#include "ui/wifi_setup.h"
typedef enum { PAIR_PREPARING, PAIR_READY, PAIR_ACTIVE, PAIR_BOUND, PAIR_ERROR } pair_screen;
typedef enum { PAIR_VIEW_STORAGE, PAIR_VIEW_RESOURCE, PAIR_VIEW_NETWORK } pair_view_error;
typedef enum { PAIR_BUTTON_NONE, PAIR_BUTTON_WIFI, PAIR_BUTTON_RETRY, PAIR_BUTTON_ACCEPT }
    pair_button;
typedef struct { pair_screen screen; pair_button button; int down; } pair_touch;
typedef struct {
    pair_screen screen;
    const char *name;
    const char *address;
    const char *fingerprint;
    const char *node_id;
    const char *error;
    pair_view_error error_kind;
    int waiting_clock;
    unsigned tick;
} pair_view;
void pair_view_draw(ui_canvas *canvas, const pair_view *view);
void pair_view_draw_themed(ui_canvas *canvas, const pair_view *view, int gentleman);
wifi_rect pair_view_retry_rect(void);
int pair_view_retry_hit(int x, int y);
wifi_rect pair_view_wifi_rect(void);
wifi_rect pair_view_accept_rect(void);
int pair_view_wifi_hit(int x, int y);
int pair_view_accept_hit(int x, int y);
const char *pair_view_error_line(pair_view_error error, unsigned line);
void pair_touch_down(pair_touch *touch, pair_screen screen, int x, int y);
pair_button pair_touch_up(pair_touch *touch, pair_screen screen, int x, int y);
#endif
