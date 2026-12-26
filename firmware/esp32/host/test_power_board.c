#include <assert.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "esp_pm.h"
#include "power_board.h"

static uint32_t now_ms;
static int fail_cpu;
static int fail_wifi;
static int cpu_calls;
static int wifi_calls;
static int cpu_logs;
static int wifi_logs;
static unsigned last_raises;

int64_t esp_timer_get_time(void)
{
    return (int64_t)now_ms * 1000;
}
int esp_clk_cpu_freq(void)
{
    return 160000000;
}
void *xSemaphoreCreateMutex(void)
{
    return (void *)1;
}
int xSemaphoreTake(void *m, unsigned timeout)
{
    (void)m;
    (void)timeout;
    return 1;
}
int xSemaphoreGive(void *m)
{
    (void)m;
    return 1;
}
int esp_pm_configure(const esp_pm_config_t *c)
{
    (void)c;
    return 0;
}
int esp_pm_lock_create(int type, int arg, const char *name, esp_pm_lock_handle_t *out)
{
    (void)type;
    (void)arg;
    (void)name;
    *out = (void *)1;
    return 0;
}
int esp_pm_lock_acquire(esp_pm_lock_handle_t lock)
{
    (void)lock;
    cpu_calls++;
    return fail_cpu ? -10 : 0;
}
int esp_pm_lock_release(esp_pm_lock_handle_t lock)
{
    (void)lock;
    cpu_calls++;
    return 0;
}
int esp_wifi_set_ps(int mode)
{
    wifi_calls++;
    return mode == 0 && fail_wifi ? -20 : 0;
}
void test_log_error(const char *fmt, ...)
{
    char text[128];
    va_list args;
    va_start(args, fmt);
    vsnprintf(text, sizeof(text), fmt, args);
    va_end(args);
    if (strstr(text, "cpu failed"))
    {
        cpu_logs++;
    }
    if (strstr(text, "wifi failed"))
    {
        wifi_logs++;
    }
}
void test_log_info(const char *fmt, ...)
{
    unsigned idle, full, mhz;
    char state[16];
    va_list args;
    va_start(args, fmt);
    char text[200];
    vsnprintf(text, sizeof(text), fmt, args);
    va_end(args);
    if (sscanf(text, "power: idle_s=%u full_s=%u state=%15s raises=%u cpu_mhz=%u",
               &idle, &full, state, &last_raises, &mhz) == 5)
    {
        assert(mhz == 160);
    }
}

int main(void)
{
    power_inputs_t input = { .voice = POWER_VOICE_IDLE, .link = POWER_LINK_CONNECTED };
    power_board_init();
    power_board_ui(false, false);
    now_ms = 5000;
    power_board_tick(&input);
    fail_cpu = 1;
    fail_wifi = 1;
    power_board_raise();
    assert(cpu_logs == 1 && wifi_logs == 1);
    int c = cpu_calls;
    int w = wifi_calls;
    now_ms = 5500;
    power_board_tick(&input);
    assert(cpu_calls == c && wifi_calls == w);
    power_board_raise();
    assert(cpu_calls == c + 1 && wifi_calls == w + 1);
    assert(cpu_logs == 1 && wifi_logs == 1);
    c = cpu_calls;
    w = wifi_calls;
    now_ms = 6499;
    power_board_tick(&input);
    assert(cpu_calls == c && wifi_calls == w);
    now_ms = 6500;
    power_board_tick(&input);
    assert(cpu_calls == c + 1 && wifi_calls == w + 1);
    assert(cpu_logs == 1 && wifi_logs == 1);
    fail_cpu = 0;
    fail_wifi = 0;
    now_ms = 7500;
    power_board_tick(&input);
    now_ms = 13000;
    power_board_tick(&input);
    input.voice = POWER_VOICE_LISTENING;
    power_board_tick(&input);
    now_ms = 60000;
    power_board_tick(&input);
    assert(last_raises == 2);
    return 0;
}
