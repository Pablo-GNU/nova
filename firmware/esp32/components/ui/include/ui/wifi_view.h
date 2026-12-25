#ifndef UI_WIFI_VIEW_H
#define UI_WIFI_VIEW_H

#include "ui/draw.h"
#include "ui/wifi_setup.h"

void wifi_view_draw(ui_canvas *c, const wifi_setup *s, unsigned tick);
void wifi_view_draw_themed(ui_canvas *c, const wifi_setup *s, unsigned tick, int gentleman);

#endif
