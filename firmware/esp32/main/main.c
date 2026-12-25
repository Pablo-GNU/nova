#include <string.h>
#include "driver/gpio.h"
#include "esp_check.h"
#include "esp_heap_caps.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "panel.h"
#include "touch.h"
#include "ui/wifi_setup.h"
#include "ui/wifi_view.h"

static const char *TAG = "terminal";

typedef struct {
    void (*scan)(wifi_setup *setup);
    void (*connect)(wifi_setup *setup, const wifi_action *action);
} net_interface;

static void local_scan(wifi_setup *setup)
{
    wifi_setup_scan_result(setup, NULL, 0);
}

static void local_connect(wifi_setup *setup, const wifi_action *action)
{
    (void)action;
    wifi_setup_failed(setup, WIFI_TIMEOUT);
}

static const net_interface net = {local_scan, local_connect};

static void dispatch(wifi_setup *setup, wifi_action *action)
{
    if (action->kind == WIFI_ACT_SCAN) net.scan(setup);
    if (action->kind == WIFI_ACT_CONNECT) net.connect(setup, action);
    volatile unsigned char *p = (volatile unsigned char *)action;
    for (size_t i = 0; i < sizeof *action; i++) p[i] = 0;
}

static void ui_task(void *arg)
{
    (void)arg;
    uint16_t *pixels = heap_caps_calloc(320 * 480, sizeof *pixels,
                                        MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!pixels) {
        ESP_LOGE(TAG, "Cannot allocate framebuffer");
        vTaskDelete(NULL);
        return;
    }
    ui_canvas canvas;
    wifi_setup setup;
    ui_canvas_init(&canvas, pixels);
    wifi_setup_init(&setup);
    wifi_action action = wifi_setup_start(&setup);
    dispatch(&setup, &action);
    int dirty = 1;
    unsigned tick = 0;
    int last_x = -1;
    int last_y = -1;
    int64_t animation_at = esp_timer_get_time();
    int64_t heap_at = animation_at;
    for (;;) {
        int event = 0;
        int x = 0;
        int y = 0;
        wifi_touch_phase phase;
        esp_err_t error = touch_poll(&event, &phase, &x, &y);
        if (error == ESP_OK && event &&
            (phase != WIFI_MOVE || x != last_x || y != last_y)) {
            wifi_setup_touch(&setup, phase, x, y, &action);
            dispatch(&setup, &action);
            dirty = 1;
            last_x = x;
            last_y = y;
        }
        int64_t now = esp_timer_get_time();
        if (now - animation_at >= 125000) {
            animation_at = now;
            tick++;
            if (setup.screen == WIFI_SEARCHING || setup.screen == WIFI_CONNECTING) dirty = 1;
        }
        if (now - heap_at >= 60000000) {
            heap_at = now;
            ESP_LOGI(TAG, "free internal=%u PSRAM=%u",
                     (unsigned)heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT),
                     (unsigned)heap_caps_get_free_size(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT));
        }
        if (dirty) {
            wifi_view_draw(&canvas, &setup, tick);
            error = panel_flush(&canvas);
            if (error != ESP_OK) ESP_LOGE(TAG, "Panel flush failed: %s", esp_err_to_name(error));
            dirty = 0;
        }
        vTaskDelay(pdMS_TO_TICKS(15));
    }
}

void app_main(void)
{
    gpio_config_t amp = {.pin_bit_mask = 1ULL << 1, .mode = GPIO_MODE_OUTPUT};
    ESP_ERROR_CHECK(gpio_config(&amp));
    ESP_ERROR_CHECK(gpio_set_level(1, 1));
    ESP_ERROR_CHECK(touch_init());
    ESP_ERROR_CHECK(panel_init());
    if (xTaskCreate(ui_task, "ui", 8192, NULL, 5, NULL) != pdPASS) {
        ESP_LOGE(TAG, "Cannot start UI task");
    }
}
