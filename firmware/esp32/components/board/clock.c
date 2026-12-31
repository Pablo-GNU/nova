#include "clock.h"
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <string.h>
#include "store.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "ui/date_text.h"
#include "esp_log.h"
#include "esp_sntp.h"

static atomic_bool synced;
static int started;
static int zone_stored, zone_save_failed;
static StaticSemaphore_t zone_mutex_buffer, update_mutex_buffer;
static SemaphoreHandle_t zone_mutex, update_mutex;
static portMUX_TYPE init_lock = portMUX_INITIALIZER_UNLOCKED;
static char current_zone[NOVA_ZONE_RULE_MAX + 1] = "CET-1CEST,M3.5.0,M10.5.0/3";

static void ensure_mutexes(void)
{
    portENTER_CRITICAL(&init_lock);
    if (!zone_mutex) {
        zone_mutex = xSemaphoreCreateMutexStatic(&zone_mutex_buffer);
        update_mutex = xSemaphoreCreateMutexStatic(&update_mutex_buffer);
    }
    portEXIT_CRITICAL(&init_lock);
}

void board_clock_set_zone(const char *rule)
{
    ensure_mutexes();
    xSemaphoreTake(update_mutex, portMAX_DELAY);
    xSemaphoreTake(zone_mutex, portMAX_DELAY);
    nova_zone_action action = nova_zone_decide(current_zone, rule, zone_stored);
    if (action.apply) {
        if (setenv("TZ", rule, 1) == 0) {
            tzset();
            strcpy(current_zone, rule);
            zone_stored = 0;
            ESP_LOGI("clock", "Time zone: %s", rule);
        } else action.save = 0;
    }
    xSemaphoreGive(zone_mutex);
    if (action.save) {
        zone_stored = store_save_zone(rule);
        if (zone_stored) zone_save_failed = 0;
        else if (!zone_save_failed) {
            ESP_LOGW("clock", "Time zone could not be saved; will retry");
            zone_save_failed = 1;
        }
    }
    xSemaphoreGive(update_mutex);
}

int board_clock_local(time_t when, struct tm *out)
{
    if (!out) return 0;
    ensure_mutexes();
    xSemaphoreTake(zone_mutex, portMAX_DELAY);
    int ok = localtime_r(&when, out) != NULL;
    xSemaphoreGive(zone_mutex);
    return ok;
}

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
    ensure_mutexes();
    char rule[NOVA_ZONE_RULE_MAX + 1];
    xSemaphoreTake(update_mutex, portMAX_DELAY);
    int loaded = store_load_zone(rule);
    if (!loaded) strcpy(rule, current_zone);
    xSemaphoreTake(zone_mutex, portMAX_DELAY);
    if (setenv("TZ", rule, 1) == 0) {
        tzset();
        strcpy(current_zone, rule);
        zone_stored = loaded;
    }
    xSemaphoreGive(zone_mutex);
    xSemaphoreGive(update_mutex);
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
    if (!board_clock_local(now, &local)) {
        return 0;
    }
    return date_text_format(&local, clock, clock_size, date, date_size);
}
