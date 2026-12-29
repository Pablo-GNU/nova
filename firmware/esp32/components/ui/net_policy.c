#include "ui/net_policy.h"
#include <string.h>

static void clear(void *data, size_t size)
{
    volatile unsigned char *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

static uint32_t advance(net_policy *p)
{
    p->generation = (p->generation + 1) & ~NET_SCAN_AUTO;
    if (!p->generation) p->generation = 1;
    return p->generation;
}

static uint32_t connect_first(net_policy *p)
{
    p->has_saved = p->networks.count != 0;
    p->candidate_count = p->candidate_next = 0;
    p->after_scan = 0;
    p->setup_attempt = 0;
    if (!p->has_saved) {
        p->state = NET_SETUP;
        p->action = NET_ACTION_NONE;
        return 0;
    }
    p->saved = p->networks.items[0];
    p->state = NET_CONNECTING;
    p->action = NET_ACTION_CONNECT;
    return advance(p);
}

void net_policy_init(net_policy *p, const wifi_networks *n)
{
    memset(p, 0, sizeof *p);
    p->backoff_seconds = 1;
    if (n && n->count <= WIFI_NETWORKS_LIMIT) p->networks = *n;
    p->has_saved = p->networks.count != 0;
}

uint32_t net_policy_boot(net_policy *p)
{
    if (p->state != NET_BOOT) return 0;
    return connect_first(p);
}

void net_policy_open_setup(net_policy *p)
{
    p->setup_online = p->state == NET_CONNECTED;
    p->backoff_seconds = 1;
    if (!p->setup_online) advance(p);
    clear(&p->pending, sizeof p->pending);
    p->setup_attempt = 0;
    p->action = NET_ACTION_NONE;
    p->state = NET_SETUP;
}

uint32_t net_policy_connect(net_policy *p, const wifi_credentials *c)
{
    if (p->state != NET_SETUP || !c || !c->ssid_len || c->ssid_len > 32 ||
        !memchr(c->password, 0, sizeof c->password)) return 0;
    const wifi_credentials *saved = wifi_networks_find(&p->networks, c->ssid, c->ssid_len);
    if (!c->password[0] && saved && saved->password[0]) return 0;
    p->pending = *c;
    p->setup_online = 0;
    p->setup_attempt = 1;
    p->state = NET_CONNECTING;
    p->action = NET_ACTION_CONNECT;
    return advance(p);
}

uint32_t net_policy_connect_saved(net_policy *p, const uint8_t *ssid, size_t len)
{
    const wifi_credentials *c = wifi_networks_find(&p->networks, ssid, len);
    return c ? net_policy_connect(p, c) : 0;
}

int net_policy_forget(net_policy *p, const uint8_t *ssid, size_t len)
{
    int clear_saved = ssid && len && len <= 32 && p->saved.ssid_len == len &&
        !memcmp(p->saved.ssid, ssid, len);
    if (!wifi_networks_remove(&p->networks, ssid, len)) return 0;
    if (clear_saved) clear(&p->saved, sizeof p->saved);
    p->has_saved = p->networks.count != 0;
    p->candidate_count = p->candidate_next = 0;
    if (p->state != NET_CONNECTED && p->state != NET_SETUP) {
        advance(p);
        clear(&p->pending, sizeof p->pending);
        p->action = NET_ACTION_NONE;
        if (p->has_saved) connect_first(p);
        else p->state = NET_SETUP;
    }
    return 1;
}

size_t net_policy_ssid_count(const net_policy *p)
{
    return p ? p->networks.count : 0;
}

int net_policy_saved_secured(const net_policy *p, size_t i)
{
    return p && i < p->networks.count && p->networks.items[i].password[0] != 0;
}

int net_policy_ssid_at(const net_policy *p, size_t i, uint8_t s[32], size_t *len)
{
    if (!p || !s || !len || i >= p->networks.count) return 0;
    *len = p->networks.items[i].ssid_len;
    memcpy(s, p->networks.items[i].ssid, *len);
    return 1;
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
    return connect_first(p);
}

int net_policy_success(net_policy *p, uint32_t generation, uint64_t now_ms)
{
    if (!generation || p->generation != generation || p->state != NET_CONNECTING) return 0;
    if (p->setup_attempt) {
        clear(&p->saved, sizeof p->saved);
        p->saved = p->pending;
        clear(&p->pending, sizeof p->pending);
    }
    wifi_networks_add(&p->networks, &p->saved);
    p->has_saved = 1;
    p->state = NET_CONNECTED;
    p->action = NET_ACTION_NONE;
    p->connected_at_ms = now_ms;
    return 1;
}

static void wait_retry(net_policy *p, uint64_t now)
{
    p->state = NET_WAITING;
    p->action = NET_ACTION_NONE;
    p->retry_at_ms = now + (uint64_t)p->backoff_seconds * 1000;
    if (p->backoff_seconds < 60) {
        p->backoff_seconds *= 2;
        if (p->backoff_seconds > 60) p->backoff_seconds = 60;
    }
}

int net_policy_failure(net_policy *p, uint32_t generation, uint64_t now)
{
    if (!generation || generation != p->generation) return 0;
    if (p->state == NET_SETUP && p->setup_online) {
        p->setup_online = 0;
        return 1;
    }
    if (p->state != NET_CONNECTING && p->state != NET_CONNECTED) return 0;
    if (p->state == NET_CONNECTED) {
        if (!p->has_saved) connect_first(p);
        else if (now >= p->connected_at_ms && now - p->connected_at_ms >= 30000) {
            p->backoff_seconds = 1;
            connect_first(p);
        } else {
            wait_retry(p, now);
        }
        return 1;
    }
    if (p->setup_attempt) {
        clear(&p->pending, sizeof p->pending);
        p->setup_attempt = 0;
        p->state = NET_SETUP;
        p->action = NET_ACTION_NONE;
        return 1;
    }
    if (!p->after_scan) {
        p->state = NET_SCANNING;
        p->action = NET_ACTION_SCAN;
        advance(p);
        return 1;
    }
    if (p->candidate_next < p->candidate_count) {
        p->saved = p->networks.items[p->candidates[p->candidate_next++]];
        p->action = NET_ACTION_CONNECT;
        advance(p);
        return 1;
    }
    wait_retry(p, now);
    return 1;
}

uint32_t net_policy_tick(net_policy *p, uint64_t now)
{
    if (p->state == NET_CONNECTED && now >= p->connected_at_ms &&
        now - p->connected_at_ms >= 30000) p->backoff_seconds = 1;
    return p->state == NET_WAITING && now >= p->retry_at_ms ? connect_first(p) : 0;
}

int net_policy_scan_result(net_policy *p, uint32_t generation, const wifi_ap *aps,
                           size_t count, uint64_t now)
{
    if (p->state != NET_SCANNING || generation != (p->generation | NET_SCAN_AUTO)) return 0;
    int strength[WIFI_NETWORKS_LIMIT];
    int reject_open[WIFI_NETWORKS_LIMIT] = {0};
    p->candidate_count = p->candidate_next = 0;
    for (size_t i = 0; i < p->networks.count; i++) {
        int best = -999;
        for (size_t j = 0; aps && j < count; j++) {
            const wifi_credentials *c = &p->networks.items[i];
            if (c->ssid_len == aps[j].ssid_len &&
                !memcmp(c->ssid, aps[j].ssid, c->ssid_len) && c->password[0] &&
                aps[j].security == WIFI_OPEN) reject_open[i] = 1;
            if (c->ssid_len != aps[j].ssid_len || memcmp(c->ssid, aps[j].ssid, c->ssid_len) ||
                (c->password[0] && aps[j].security != WIFI_SECURED) ||
                (!c->password[0] && aps[j].security != WIFI_OPEN)) continue;
            if (aps[j].rssi > best) best = aps[j].rssi;
        }
        if (best == -999) continue;
        size_t pos = p->candidate_count++;
        while (pos && strength[pos - 1] < best) {
            strength[pos] = strength[pos - 1];
            p->candidates[pos] = p->candidates[pos - 1];
            pos--;
        }
        strength[pos] = best;
        p->candidates[pos] = (uint8_t)i;
    }
    if (!p->candidate_count) {
        for (size_t i = 0; i < p->networks.count; i++) {
            if (!reject_open[i]) p->candidates[p->candidate_count++] = (uint8_t)i;
        }
    }
    if (!p->candidate_count) {
        wait_retry(p, now);
        return 1;
    }
    p->after_scan = 1;
    p->saved = p->networks.items[p->candidates[p->candidate_next++]];
    p->state = NET_CONNECTING;
    p->action = NET_ACTION_CONNECT;
    advance(p);
    return 1;
}

net_action net_policy_next(net_policy *p, uint32_t *generation)
{
    net_action a = p->action;
    p->action = NET_ACTION_NONE;
    if (generation) {
        *generation = a == NET_ACTION_NONE ? 0 :
            p->generation | (a == NET_ACTION_SCAN ? NET_SCAN_AUTO : 0);
    }
    return a;
}

void net_policy_wipe(net_policy *p)
{
    clear(p, sizeof *p);
}
