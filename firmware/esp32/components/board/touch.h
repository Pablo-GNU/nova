#pragma once
#include "esp_err.h"
#include "ui/wifi_setup.h"
esp_err_t touch_init(void);
esp_err_t touch_poll(int *event, wifi_touch_phase *phase, int *x, int *y);
