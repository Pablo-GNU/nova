#include "ui/wifi_networks.h"
#include <string.h>

static void clear(void *p, size_t n)
{
    volatile uint8_t *b = p;
    while (n--) *b++ = 0;
}

uint32_t wifi_networks_fingerprint(const uint8_t *p, size_t n)
{
    uint32_t v = 2166136261u;
    while (n--) v = (v ^ *p++) * 16777619u;
    return v ? v : 1;
}

size_t wifi_networks_count(const wifi_networks *n)
{
    return n ? n->count : 0;
}

int wifi_networks_remove(wifi_networks *n, const uint8_t *ssid, size_t len)
{
    if (!n || !ssid || !len || len > 32 || n->count > WIFI_NETWORKS_LIMIT) return 0;
    for (size_t i = 0; i < n->count; i++) {
        if (n->items[i].ssid_len != len || memcmp(n->items[i].ssid, ssid, len)) continue;
        clear(&n->items[i], sizeof n->items[i]);
        memmove(&n->items[i], &n->items[i + 1], (n->count - i - 1) * sizeof n->items[0]);
        clear(&n->items[--n->count], sizeof n->items[0]);
        return 1;
    }
    return 0;
}

int wifi_networks_add(wifi_networks *n, const wifi_credentials *c)
{
    if (!n || !c || !c->ssid_len || c->ssid_len > 32 || n->count > WIFI_NETWORKS_LIMIT ||
        !memchr(c->password, 0, sizeof c->password)) return 0;
    wifi_credentials copy = *c;
    (void)wifi_networks_remove(n, copy.ssid, copy.ssid_len);
    if (n->count == WIFI_NETWORKS_LIMIT) clear(&n->items[--n->count], sizeof n->items[0]);
    memmove(&n->items[1], &n->items[0], n->count * sizeof n->items[0]);
    n->items[0] = copy;
    n->count++;
    clear(&copy, sizeof copy);
    return 1;
}

int wifi_networks_encode(const wifi_networks *n, uint32_t replaced, uint8_t *b, size_t size)
{
    if (!n || !b || size != WIFI_NETWORKS_BLOB_SIZE || n->count > WIFI_NETWORKS_LIMIT) return 0;
    memset(b, 0, size);
    b[0] = 2;
    b[1] = (uint8_t)n->count;
    for (size_t i = 0; i < n->count; i++) {
        if (!wifi_credentials_encode(b + 2 + i * WIFI_CREDENTIAL_BLOB_SIZE,
                                     WIFI_CREDENTIAL_BLOB_SIZE, &n->items[i])) {
            clear(b, size);
            return 0;
        }
    }
    for (unsigned i = 0; i < 4; i++) b[size - 8 + i] = (uint8_t)(replaced >> (8 * i));
    uint32_t sum = wifi_networks_fingerprint(b, size - 4);
    for (unsigned i = 0; i < 4; i++) b[size - 4 + i] = (uint8_t)(sum >> (8 * i));
    return 1;
}

int wifi_networks_decode(wifi_networks *n, uint32_t *replaced, const uint8_t *b, size_t size)
{
    if (!n || !replaced || !b || size != WIFI_NETWORKS_BLOB_SIZE || b[0] != 2 ||
        b[1] > WIFI_NETWORKS_LIMIT) return 0;
    uint32_t sum = wifi_networks_fingerprint(b, size - 4);
    for (unsigned i = 0; i < 4; i++) {
        if (b[size - 4 + i] != (uint8_t)(sum >> (8 * i))) return 0;
    }
    wifi_networks_wipe(n);
    for (size_t i = 0; i < b[1]; i++) {
        if (!wifi_credentials_decode(&n->items[i], b + 2 + i * WIFI_CREDENTIAL_BLOB_SIZE,
                                     WIFI_CREDENTIAL_BLOB_SIZE)) {
            wifi_networks_wipe(n);
            return 0;
        }
        for (size_t j = 0; j < i; j++) {
            if (n->items[j].ssid_len == n->items[i].ssid_len &&
                !memcmp(n->items[j].ssid, n->items[i].ssid, n->items[i].ssid_len)) {
                wifi_networks_wipe(n);
                return 0;
            }
        }
        n->count++;
    }
    for (size_t i = 2 + n->count * WIFI_CREDENTIAL_BLOB_SIZE; i < size - 8; i++) {
        if (b[i]) {
            wifi_networks_wipe(n);
            return 0;
        }
    }
    *replaced = 0;
    for (unsigned i = 0; i < 4; i++) *replaced |= (uint32_t)b[size - 8 + i] << (8 * i);
    return 1;
}

static int same(const wifi_credentials *a, const wifi_credentials *b)
{
    return a->ssid_len == b->ssid_len && a->ssid_len <= 32 &&
        !memcmp(a->ssid, b->ssid, a->ssid_len) &&
        !strncmp(a->password, b->password, sizeof a->password);
}

int wifi_networks_merge(wifi_networks *n, const wifi_credentials *c)
{
    if (!n || !c || !c->ssid_len) return 0;
    if (n->count && same(&n->items[0], c)) return 0;
    return wifi_networks_add(n, c);
}

int wifi_networks_equal(const wifi_networks *a, const wifi_networks *b)
{
    if (!a || !b || a->count > WIFI_NETWORKS_LIMIT || a->count != b->count) return 0;
    for (size_t i = 0; i < a->count; i++) {
        if (!same(&a->items[i], &b->items[i])) return 0;
    }
    return 1;
}

const wifi_credentials *wifi_networks_find(const wifi_networks *n, const uint8_t *s, size_t l)
{
    if (!n || !s || !l || l > 32 || n->count > WIFI_NETWORKS_LIMIT) return NULL;
    for (size_t i = 0; i < n->count; i++) {
        if (n->items[i].ssid_len == l && !memcmp(n->items[i].ssid, s, l)) return &n->items[i];
    }
    return NULL;
}

void wifi_networks_wipe(wifi_networks *n)
{
    if (n) clear(n, sizeof *n);
}
