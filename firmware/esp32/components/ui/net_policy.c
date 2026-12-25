#include "ui/net_policy.h"
#include <string.h>

static void clear(void *data, size_t size)
{
    volatile unsigned char *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

static uint32_t next_generation(net_policy *p)
{
    p->generation++;
    if (!p->generation) p->generation++;
    return p->generation;
}

static uint32_t connect_saved(net_policy *p)
{
    if (!p->has_saved) {
        p->state = NET_SETUP;
        return 0;
    }
    p->setup_attempt = 0;
    p->state = NET_CONNECTING;
    return next_generation(p);
}

void net_policy_init(net_policy *p, const wifi_credentials *saved)
{
    memset(p, 0, sizeof *p);
    p->backoff_seconds = 1;
    if (saved && saved->ssid_len && saved->ssid_len <= 32) {
        p->saved = *saved;
        p->has_saved = 1;
    }
}

uint32_t net_policy_boot(net_policy *p)
{
    if (p->state != NET_BOOT) return 0;
    return connect_saved(p);
}

void net_policy_open_setup(net_policy *p)
{
    p->setup_online = p->state == NET_CONNECTED;
    if (!p->setup_online) next_generation(p);
    clear(&p->pending, sizeof p->pending);
    p->setup_attempt = 0;
    p->state = NET_SETUP;
}

uint32_t net_policy_connect(net_policy *p, const wifi_credentials *credentials)
{
    if (p->state != NET_SETUP || !credentials || !credentials->ssid_len ||
        credentials->ssid_len > 32) return 0;
    p->pending = *credentials;
    p->setup_online = 0;
    p->setup_attempt = 1;
    p->state = NET_CONNECTING;
    return next_generation(p);
}

uint32_t net_policy_close(net_policy *p)
{
    if (p->state != NET_SETUP) return 0;
    clear(&p->pending, sizeof p->pending);
    p->backoff_seconds = 1;
    if (p->setup_online) {
        p->setup_online = 0;
        p->state = NET_CONNECTED;
        return 0;
    }
    return connect_saved(p);
}

int net_policy_success(net_policy *p, uint32_t generation)
{
    if (!generation || p->generation != generation || p->state != NET_CONNECTING) return 0;
    if (p->setup_attempt) {
        clear(&p->saved, sizeof p->saved);
        p->saved = p->pending;
        p->has_saved = 1;
        clear(&p->pending, sizeof p->pending);
    }
    p->state = NET_CONNECTED;
    p->backoff_seconds = 1;
    return 1;
}

int net_policy_failure(net_policy *p, uint32_t generation, uint64_t now_ms)
{
    if (!generation || generation != p->generation) return 0;
    if (p->state == NET_SETUP && p->setup_online) {
        p->setup_online = 0;
        return 1;
    }
    if (p->state != NET_CONNECTING && p->state != NET_CONNECTED) return 0;
    if (p->state == NET_CONNECTING && p->setup_attempt) {
        clear(&p->pending, sizeof p->pending);
        p->state = NET_SETUP;
        p->setup_attempt = 0;
    } else {
        p->state = NET_WAITING;
        p->setup_attempt = 0;
        p->retry_at_ms = now_ms + (uint64_t)p->backoff_seconds * 1000;
        if (p->backoff_seconds < 60) {
            p->backoff_seconds *= 2;
            if (p->backoff_seconds > 60) p->backoff_seconds = 60;
        }
    }
    return 1;
}

uint32_t net_policy_tick(net_policy *p, uint64_t now_ms)
{
    if (p->state != NET_WAITING || now_ms < p->retry_at_ms) return 0;
    return connect_saved(p);
}

void net_policy_wipe(net_policy *p)
{
    clear(p, sizeof *p);
}
