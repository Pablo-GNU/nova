#include "clock.h"
#include <stdatomic.h>
#include "esp_log.h"
#include "esp_sntp.h"

static atomic_bool synced;
static int started;

static void synchronized(struct timeval *time_value)
{
    (void)time_value;
    atomic_store(&synced, 1);
    ESP_LOGI("clock", "Time synchronized");
}

void board_clock_start(void)
{
    if (started) return;
    started = 1;
    esp_sntp_setoperatingmode(SNTP_OPMODE_POLL);
    esp_sntp_setservername(0, "pool.ntp.org");
    esp_sntp_set_time_sync_notification_cb(synchronized);
    esp_sntp_init();
    ESP_LOGI("clock", "Time synchronization started");
}

int board_clock_valid(void)
{
    return atomic_load(&synced);
}
