#ifndef UI_QR_VIEW_H
#define UI_QR_VIEW_H
#include "ui/draw.h"
/* Draws byte-mode level M QR in versions 1-10, centred with a four-module quiet zone.
 * Returns pixels per module, or 0 without drawing if empty, too long or too small. */
int qr_view_draw(ui_canvas *c, int x, int y, int w, int h, const char *text);
void qr_view_wipe(void);
#endif
