#pragma once
#include "esp_err.h"
#include "ui/draw.h"
esp_err_t panel_init(void);
esp_err_t panel_flush(ui_canvas *canvas);
