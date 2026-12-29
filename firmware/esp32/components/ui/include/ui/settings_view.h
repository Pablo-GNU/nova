#ifndef UI_SETTINGS_VIEW_H
#define UI_SETTINGS_VIEW_H

#include "ui/draw.h"

typedef enum {
    SETTINGS_HIT_NONE, SETTINGS_HIT_BACK, SETTINGS_HIT_VOLUME_DOWN,
    SETTINGS_HIT_VOLUME_UP, SETTINGS_HIT_MUTE, SETTINGS_HIT_WIFI, SETTINGS_HIT_AVATAR,
    SETTINGS_HIT_QUIET, SETTINGS_HIT_LINKS
} settings_hit;

typedef enum {
    SETTINGS_TAILSCALE_UNAVAILABLE, SETTINGS_TAILSCALE_OFF, SETTINGS_TAILSCALE_CONNECTING,
    SETTINGS_TAILSCALE_LOGIN, SETTINGS_TAILSCALE_CONNECTED
} settings_tailscale;

typedef struct {
    unsigned volume;
    int muted;
    const char *network_name;
    int gentleman;
    int style_failed;
    settings_hit pressed;
    int quiet;
    int quiet_supported;
    int quiet_failed;
    settings_tailscale tailscale;
    const char *tailscale_ip;
    const char *tailscale_name;
} settings_view;

void settings_view_draw(ui_canvas *canvas, const settings_view *view);
settings_hit settings_view_hit(int x, int y);

#endif
