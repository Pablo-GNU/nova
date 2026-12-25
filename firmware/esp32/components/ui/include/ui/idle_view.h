#ifndef UI_IDLE_VIEW_H
#define UI_IDLE_VIEW_H
#include "ui/draw.h"
#include "ui/wifi_setup.h"
void idle_view_draw(ui_canvas *canvas, const uint8_t *ssid, size_t length);
wifi_rect idle_view_button_rect(void);
int idle_view_hit(int x, int y);
#endif
