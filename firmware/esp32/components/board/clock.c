#include "clock.h"
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include "ui/date_text.h"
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
    setenv("TZ", "CET-1CEST,M3.5.0,M10.5.0/3", 1);
    tzset();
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

int board_clock_text(char *clock, size_t clock_size, char *date, size_t date_size)
{
    if (!clock || !date || !clock_size || !date_size) {
        return 0;
    }
    if (!board_clock_valid()) {
        snprintf(clock, clock_size, "--:--");
        date[0] = '\0';
        return 0;
    }
    time_t now = time(NULL);
    struct tm local;
    if (!localtime_r(&now, &local)) {
        return 0;
    }
    return date_text_format(&local, clock, clock_size, date, date_size);
}
