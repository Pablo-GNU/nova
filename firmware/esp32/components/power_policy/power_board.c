#include "power_board.h"
#include "sdkconfig.h"

#if CONFIG_NOVA_POWER_SAVE
#include <stdatomic.h>
#include <string.h>
#include "esp_log.h"
#include "esp_pm.h"
#include "esp_private/esp_clk.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "power_runtime.h"

static power_runtime runtime;
static esp_pm_lock_handle_t cpu_lock;
static SemaphoreHandle_t mutex;
static atomic_bool ready;
static atomic_bool ui_screen_active = true;
static atomic_bool ui_setup_open = true;
static bool failed;
static bool cpu_error_reported;
static bool wifi_error_reported;
static uint32_t last_failure_ms;
static uint32_t last_account_ms;
static uint32_t last_report_ms;
static uint64_t idle_ms;
static uint64_t full_ms;
static unsigned raises;

static void account(uint32_t now)
{
    uint32_t elapsed = now - last_account_ms;
    if (runtime.state.mode == POWER_IDLE)
    {
        idle_ms += elapsed;
    }
    else
    {
        full_ms += elapsed;
    }
    last_account_ms = now;
}

static int set_wifi(void *ctx, int full)
{
    (void)ctx;
    int error = esp_wifi_set_ps(full ? WIFI_PS_NONE : WIFI_PS_MIN_MODEM);
    if (!error)
    {
        wifi_error_reported = false;
    }
    return error;
}

static int set_cpu(void *ctx, int full)
{
    (void)ctx;
    int error = full ? esp_pm_lock_acquire(cpu_lock) : esp_pm_lock_release(cpu_lock);
    if (!error)
    {
        cpu_error_reported = false;
    }
    return error;
}

static void report_error(void *ctx, const char *operation, int error)
{
    (void)ctx;
    failed = true;
    last_failure_ms = (uint32_t)(esp_timer_get_time() / 1000);
    bool *reported = strcmp(operation, "cpu") == 0 ? &cpu_error_reported :
        &wifi_error_reported;
    if (!*reported)
    {
        ESP_LOGE("power", "%s failed: %d", operation, error);
        *reported = true;
    }
}

void power_board_init(void)
{
    esp_err_t error = esp_wifi_set_ps(WIFI_PS_NONE);
    if (error != ESP_OK)
    {
        ESP_LOGE("power", "initial wifi failed: %d", (int)error);
        return;
    }
    mutex = xSemaphoreCreateMutex();
    if (!mutex)
    {
        ESP_LOGE("power", "mutex allocation failed");
        return;
    }
    esp_pm_config_t config = { .max_freq_mhz = 160, .min_freq_mhz = 80,
                               .light_sleep_enable = false };
    error = esp_pm_configure(&config);
    if (error == ESP_OK)
    {
        error = esp_pm_lock_create(ESP_PM_CPU_FREQ_MAX, 0, "nova-power", &cpu_lock);
    }
    if (error == ESP_OK)
    {
        error = esp_pm_lock_acquire(cpu_lock);
    }
    if (error != ESP_OK)
    {
        ESP_LOGE("power", "initial CPU power setup failed: %d", (int)error);
        config.min_freq_mhz = 160;
        esp_err_t fallback = esp_pm_configure(&config);
        if (fallback != ESP_OK)
        {
            ESP_LOGE("power", "CPU fallback failed: %d", (int)fallback);
        }
        return;
    }
    power_runtime_ops ops = { set_wifi, set_cpu, report_error, NULL };
    uint32_t now = (uint32_t)(esp_timer_get_time() / 1000);
    power_runtime_init(&runtime, &ops, now);
    last_account_ms = now;
    last_report_ms = now;
    atomic_store(&ready, true);
}

void power_board_raise(void)
{
    if (!atomic_load(&ready))
    {
        return;
    }
    xSemaphoreTake(mutex, portMAX_DELAY);
    uint32_t now = (uint32_t)(esp_timer_get_time() / 1000);
    account(now);
    power_mode previous = runtime.state.mode;
    failed = false;
    (void)power_runtime_raise(&runtime, now);
    if (previous == POWER_IDLE && runtime.state.mode == POWER_FULL)
    {
        raises++;
    }
    xSemaphoreGive(mutex);
}

void power_board_ui(bool screen_active, bool setup_open)
{
    atomic_store(&ui_screen_active, screen_active);
    atomic_store(&ui_setup_open, setup_open);
}

void power_board_tick(const power_inputs_t *inputs)
{
    if (!inputs || !atomic_load(&ready))
    {
        return;
    }
    xSemaphoreTake(mutex, portMAX_DELAY);
    uint32_t now = (uint32_t)(esp_timer_get_time() / 1000);
    account(now);
    power_mode previous = runtime.state.mode;
    if (failed)
    {
        if ((uint32_t)(now - last_failure_ms) >= 1000)
        {
            failed = false;
            (void)power_runtime_raise(&runtime, now);
        }
    }
    else
    {
        power_inputs_t combined = *inputs;
        combined.screen_active |= atomic_load(&ui_screen_active);
        combined.setup_open |= atomic_load(&ui_setup_open);
        power_runtime_tick(&runtime, &combined, now);
    }
    if (previous == POWER_IDLE && runtime.state.mode == POWER_FULL)
    {
        raises++;
    }
    if (now - last_report_ms >= 60000)
    {
        ESP_LOGI("power", "power: idle_s=%u full_s=%u state=%s raises=%u cpu_mhz=%u",
                 (unsigned)(idle_ms / 1000), (unsigned)(full_ms / 1000),
                 runtime.state.mode == POWER_IDLE ? "IDLE" : "FULL", raises,
                 (unsigned)(esp_clk_cpu_freq() / 1000000));
        idle_ms = 0;
        full_ms = 0;
        raises = 0;
        last_report_ms = now;
    }
    xSemaphoreGive(mutex);
}
#else
void power_board_init(void)
{
}

void power_board_raise(void)
{
}

void power_board_tick(const power_inputs_t *inputs)
{
    (void)inputs;
}

void power_board_ui(bool screen_active, bool setup_open)
{
    (void)screen_active;
    (void)setup_open;
}
#endif
