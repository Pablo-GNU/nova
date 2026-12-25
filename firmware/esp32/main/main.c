#include <string.h>
#include "driver/gpio.h"
#include "esp_check.h"
#include "esp_heap_caps.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "panel.h"
#include "pair_alloc.h"
#include "pair_service.h"
#include "store.h"
#include "touch.h"
#include "wifi.h"
#include "ui/idle_view.h"
#include "ui/net_policy.h"
#include "ui/wifi_setup.h"
#include "ui/wifi_view.h"

static const char *TAG = "terminal";

typedef struct {
    wifi_setup setup;
    net_policy policy;
    uint32_t scan_request;
    int setup_visible;
    int idle_pressed;
} app_state;

static void wipe(void *data, size_t size)
{
    volatile unsigned char *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

static void connect_saved(app_state *app, uint32_t generation)
{
    if (generation) wifi_driver_connect(&app->policy.saved, generation, 0);
}

static void dispatch(app_state *app, wifi_action *action)
{
    if (action->kind == WIFI_ACT_SCAN) {
        app->scan_request++;
        if (!app->scan_request) app->scan_request++;
        wifi_driver_scan(app->scan_request);
    } else if (action->kind == WIFI_ACT_CONNECT) {
        wifi_credentials credentials = {0};
        credentials.ssid_len = action->ssid_len;
        memcpy(credentials.ssid, action->ssid, action->ssid_len);
        memcpy(credentials.password, action->password, sizeof credentials.password);
        uint32_t generation = net_policy_connect(&app->policy, &credentials);
        if (generation) {
            pair_service_network(0, 0);
            wifi_driver_connect(&credentials, generation, 1);
        }
        wipe(&credentials, sizeof credentials);
    } else if (action->kind == WIFI_ACT_CLOSE) {
        app->setup_visible = 0;
        if (app->policy.state == NET_SETUP) {
            uint32_t generation = net_policy_close(&app->policy);
            connect_saved(app, generation);
            if (!app->policy.has_saved) app->setup_visible = 1;
        }
        wifi_setup_wipe(&app->setup);
    }
    wipe(action, sizeof *action);
}

static void open_setup(app_state *app)
{
    if (app->policy.state == NET_CONNECTING) wifi_driver_stop();
    net_policy_open_setup(&app->policy);
    wifi_setup_init(&app->setup);
    app->setup_visible = 1;
    wifi_action action = wifi_setup_start_allow_close(&app->setup, app->policy.has_saved);
    dispatch(app, &action);
}

static void network_event(app_state *app, const net_event *event, uint64_t now)
{
    if (event->kind == NET_EVENT_SCAN) {
        if (app->setup_visible && event->generation == app->scan_request) {
            wifi_ap aps[40];
            size_t count = wifi_driver_scan_copy(aps, 40);
            wifi_setup_scan_result(&app->setup, aps, count);
        }
    } else if (event->kind == NET_EVENT_CONNECTED) {
        int setup_attempt = app->policy.setup_attempt;
        if (net_policy_success(&app->policy, event->generation)) {
            pair_service_network(1, event->ipv4);
            if (setup_attempt) {
                (void)store_save(&app->policy.saved);
                wifi_setup_connected(&app->setup);
            } else {
                app->setup_visible = 0;
            }
        }
    } else if (event->kind == NET_EVENT_FAILED) {
        int setup_attempt = app->policy.setup_attempt;
        if (net_policy_failure(&app->policy, event->generation, now)) {
            pair_service_network(0, 0);
            if (setup_attempt) wifi_setup_failed(&app->setup, event->error);
            else if (app->policy.state != NET_SETUP) app->setup_visible = 0;
        }
    }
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
    app_state app = {0};
    wifi_credentials saved = {0};
    int have_saved = store_load(&saved);
    net_policy_init(&app.policy, have_saved ? &saved : NULL);
    wipe(&saved, sizeof saved);
    wifi_setup_init(&app.setup);
    uint32_t generation = net_policy_boot(&app.policy);
    if (generation) {
        connect_saved(&app, generation);
        app.setup_visible = 1;
        app.setup.screen = WIFI_CONNECTING;
        app.setup.ssid_len = app.policy.saved.ssid_len;
        memcpy(app.setup.ssid, app.policy.saved.ssid, app.setup.ssid_len);
    } else {
        app.setup_visible = 1;
        wifi_action action = wifi_setup_start(&app.setup);
        dispatch(&app, &action);
    }
    ui_canvas canvas;
    ui_canvas_init(&canvas, pixels);
    int dirty = 1;
    unsigned tick = 0;
    int last_x = -1;
    int last_y = -1;
    int64_t animation_at = esp_timer_get_time();
    int64_t heap_at = animation_at;
    for (;;) {
        int64_t now_us = esp_timer_get_time();
        uint64_t now_ms = (uint64_t)now_us / 1000;
        net_event network;
        while (wifi_driver_poll(&network)) {
            network_event(&app, &network, now_ms);
            dirty = 1;
        }
        pair_event pairing;
        while (pair_service_poll(&pairing)) {
            ESP_LOGI(TAG, "pair state=%d error=%d", pairing.state, pairing.error);
        }
        generation = net_policy_tick(&app.policy, now_ms);
        if (generation) connect_saved(&app, generation);
        int event = 0;
        int x = 0;
        int y = 0;
        wifi_touch_phase phase;
        esp_err_t error = touch_poll(&event, &phase, &x, &y);
        if (error == ESP_OK && event &&
            (phase != WIFI_MOVE || x != last_x || y != last_y)) {
            if (app.setup_visible) {
                wifi_action action;
                wifi_setup_touch(&app.setup, phase, x, y, &action);
                dispatch(&app, &action);
            } else if (phase == WIFI_DOWN) {
                app.idle_pressed = idle_view_hit(x, y);
            } else if (phase == WIFI_UP) {
                if (app.idle_pressed && idle_view_hit(x, y)) open_setup(&app);
                app.idle_pressed = 0;
            }
            dirty = 1;
            last_x = x;
            last_y = y;
        }
        if (now_us - animation_at >= 125000) {
            animation_at = now_us;
            tick++;
            if (app.setup_visible && (app.setup.screen == WIFI_SEARCHING ||
                                      app.setup.screen == WIFI_CONNECTING)) dirty = 1;
        }
        if (now_us - heap_at >= 60000000) {
            heap_at = now_us;
            ESP_LOGI(TAG, "free internal=%u PSRAM=%u",
                     (unsigned)heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT),
                     (unsigned)heap_caps_get_free_size(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT));
        }
        if (dirty) {
            if (app.setup_visible) wifi_view_draw(&canvas, &app.setup, tick);
            else if (app.policy.state == NET_CONNECTED) {
                idle_view_draw(&canvas, app.policy.saved.ssid, app.policy.saved.ssid_len);
            } else idle_view_draw(&canvas, NULL, 0);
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
    (void)store_init();
    ESP_ERROR_CHECK(pair_alloc_init() == 0 ? ESP_OK : ESP_FAIL);
    ESP_ERROR_CHECK(pair_service_init());
    ESP_ERROR_CHECK(wifi_driver_init());
    if (xTaskCreate(ui_task, "ui", 12288, NULL, 5, NULL) != pdPASS) {
        ESP_LOGE(TAG, "Cannot start UI task");
    }
}
