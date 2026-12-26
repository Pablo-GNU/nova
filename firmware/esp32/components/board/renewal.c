#include "renewal.h"
#include "power_board.h"

#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_random.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "nova/identity.h"
#include "nova_net.h"

#define REQUEST_CAP (2 * NOVA_IDENTITY_CSR_DER_MAX + 512)
#define POLL_MS 3600000ULL
#define FLIGHT_MS 130000ULL

static nova_link_state previous;
static unsigned handled_attempt;
static uint64_t last_poll;
static uint64_t sent_at;
static int poll_now;
static int flight;

static uint64_t ticks(void)
{
    return (uint64_t)esp_timer_get_time() / 1000;
}

static int contains_marker(const uint8_t *data, size_t length)
{
    static const char marker[] = "\"cert.renew.result\"";
    size_t limit = length < 512 ? length : 512;
    for (size_t i = 0; i + sizeof(marker) - 1 <= limit; i++) {
        if (!memcmp(data + i, marker, sizeof(marker) - 1)) {
            return 1;
        }
    }
    return 0;
}

int renewal_message(nova_ws_type type, const uint8_t *data, size_t length)
{
    if (type != NOVA_WS_TEXT || !flight || !data ||
        (length < 65536 && !contains_marker(data, length))) {
        return 0;
    }
    nova_renewer *r = nova_net_renewer();
    if (!r) {
        flight = 0;
        return 0;
    }
    uint64_t start = ticks();
    int result = nova_renewer_reply(r, (const char *)data, length, (int64_t)time(NULL));
    uint64_t elapsed = ticks() - start;
    if (result == NOVA_RENEWER_IGNORED) {
        return 0;
    }
    flight = 0;
    if (result == NOVA_RENEWER_STORED) {
        ESP_LOGI("renewal", "renewal stored in %llu ms", (unsigned long long)elapsed);
    } else if (result == NOVA_RENEWER_FAILED) {
        ESP_LOGW("renewal", "renewal refused or failed in %llu ms",
                 (unsigned long long)elapsed);
    } else {
        ESP_LOGW("renewal", "renewal invalid in %llu ms", (unsigned long long)elapsed);
    }
    ESP_LOGI("renewal", "reply stack=%u", (unsigned)uxTaskGetStackHighWaterMark(NULL));
    return 1;
}

void renewal_step(nova_link *link, nova_link_state state, nova_link_reason reason, int quiet)
{
    nova_renewer *r = nova_net_renewer();
    int64_t now = (int64_t)time(NULL);
    uint64_t current = ticks();
    if (state == NOVA_LINK_CONNECTED && previous != NOVA_LINK_CONNECTED) {
        if (r && nova_net_used_renewer()) {
            int result = nova_renewer_accepted(r);
            if (result == 1) {
                ESP_LOGI("renewal", "certificate promoted");
            } else if (result < 0) {
                ESP_LOGW("renewal", "certificate promotion failed");
            }
        }
        poll_now = 1;
    }
    if (state != NOVA_LINK_CONNECTED && previous == NOVA_LINK_CONNECTED) {
        if (r) {
            nova_renewer_disconnected(r, now);
        }
        flight = 0;
    }
    previous = state;
    if (state == NOVA_LINK_WAITING && reason == NOVA_LINK_REASON_REFUSED &&
        nova_net_attempts() != handled_attempt) {
        handled_attempt = nova_net_attempts();
        if (r && nova_net_used_renewer() && nova_renewer_refused(r, now) == 1) {
            ESP_LOGW("renewal", "pending certificate refused; retrying previous certificate");
            nova_link_retry(link);
        }
    }
    if (!r || state != NOVA_LINK_CONNECTED || !quiet ||
        (!poll_now && current - last_poll < POLL_MS &&
         (!flight || current - sent_at < FLIGHT_MS))) {
        return;
    }
    power_board_raise();
    poll_now = 0;
    last_poll = current;
    if (flight && current - sent_at >= FLIGHT_MS) {
        flight = 0;
    }
    char *buffer = heap_caps_malloc(REQUEST_CAP, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!buffer) {
        ESP_LOGW("renewal", "request allocation failed");
        return;
    }
    nova_env_t env = {0};
    env.now_ms = now > 0 ? (uint64_t)now * 1000 : 0;
    env.node = nova_net_node();
    esp_fill_random(env.random, sizeof(env.random));
    uint64_t start = ticks();
    int length = nova_renewer_poll(r, nova_link_accepted_minor(link), now, &env, buffer,
                                   REQUEST_CAP);
    if (length > 0) {
        if (nova_link_send(link, NOVA_WS_TEXT, (const uint8_t *)buffer, (size_t)length) == 0) {
            nova_renewer_sent(r, (int64_t)time(NULL));
            flight = 1;
            sent_at = ticks();
            ESP_LOGI("renewal", "renewal requested in %llu ms",
                     (unsigned long long)(sent_at - start));
        } else {
            nova_renewer_disconnected(r, (int64_t)time(NULL));
        }
        ESP_LOGI("renewal", "request stack=%u", (unsigned)uxTaskGetStackHighWaterMark(NULL));
    } else if (length < 0) {
        ESP_LOGW("renewal", "renewal poll failed");
    }
    free(buffer);
}
