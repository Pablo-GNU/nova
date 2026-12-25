#pragma once
#include "esp_err.h"
#include "ui/draw.h"
esp_err_t panel_init(void);
esp_err_t panel_flush(ui_canvas *canvas);
/* Call panel operations from the same task as panel_flush; they are not thread-safe. */
esp_err_t panel_backlight(unsigned percent);
/* Sleep retention is not guaranteed: redraw the canvas after waking. */
esp_err_t panel_sleep(int on);
