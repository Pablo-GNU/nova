#include "trust_service.h"

#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "esp_heap_caps.h"
#include "esp_random.h"
#include "identity_store.h"
#include "nova/parse.h"
#include "nova/trust_message.h"
#include "nova_net.h"
#include "ui/bound_record.h"
#include "ui/record.h"

#define PSRAM (MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT)
#define BOUND_CAP 65536u
#define MESSAGE_CAP (2u * NOVA_TRUST_CA_MAX + 2u * NOVA_TRUST_SIGNATURE_MAX + 2048u)

static uint8_t *pending;
static size_t pending_len;

static void clear_pending(void)
{
    free(pending);
    pending = NULL;
    pending_len = 0;
}

static int hex_digit(uint8_t c)
{
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'a' && c <= 'f') {
        return c - 'a' + 10;
    }
    if (c >= 'A' && c <= 'F') {
        return c - 'A' + 10;
    }
    return -1;
}

static int string_is(const uint8_t *data, size_t start, size_t end, const char *expected)
{
    size_t index = 0;
    for (size_t i = start + 1; i < end; i++) {
        unsigned c = data[i];
        if (c == '\\') {
            if (++i >= end) {
                return 0;
            }
            c = data[i];
            if (c == 'u') {
                unsigned value = 0;
                if (end - i <= 4) {
                    return 0;
                }
                for (size_t j = 0; j < 4; j++) {
                    int digit = hex_digit(data[++i]);
                    if (digit < 0) {
                        return 0;
                    }
                    value = value * 16 + (unsigned)digit;
                }
                c = value;
            } else {
                return 0;
            }
        }
        if (!expected[index] || c != (unsigned char)expected[index++]) {
            return 0;
        }
    }
    return expected[index] == 0;
}

static int contains_type(const uint8_t *data, size_t length)
{
    if (!data || length < 2) {
        return 0;
    }
    size_t depth = 0;
    for (size_t i = 0; i < length; i++) {
        if (data[i] == '{' || data[i] == '[') {
            depth++;
            continue;
        }
        if (data[i] == '}' || data[i] == ']') {
            if (depth) {
                depth--;
            }
            continue;
        }
        if (data[i] != '"') {
            continue;
        }
        size_t start = i++;
        while (i < length && data[i] != '"') {
            if (data[i] == '\\' && i + 1 < length) {
                i++;
            }
            i++;
        }
        if (i == length) {
            return 0;
        }
        if (depth != 1 || !string_is(data, start, i, "type")) {
            continue;
        }
        size_t j = i + 1;
        while (j < length && (data[j] == ' ' || data[j] == '\t' || data[j] == '\r' ||
            data[j] == '\n')) {
            j++;
        }
        if (j == length || data[j++] != ':') {
            continue;
        }
        while (j < length && (data[j] == ' ' || data[j] == '\t' || data[j] == '\r' ||
            data[j] == '\n')) {
            j++;
        }
        if (j == length || data[j] != '"') {
            continue;
        }
        size_t end = j + 1;
        while (end < length && data[end] != '"') {
            if (data[end] == '\\' && end + 1 < length) {
                end++;
            }
            end++;
        }
        if (end < length && string_is(data, j, end, "trust.update")) {
            return 1;
        }
    }
    return 0;
}

int trust_message(nova_ws_type type, const uint8_t *data, size_t length)
{
    if (type != NOVA_WS_TEXT || !contains_type(data, length)) {
        return 0;
    }
    if (length > MESSAGE_CAP) {
        return 1;
    }
    if (pending) {
        return 1;
    }
    pending = heap_caps_malloc(length, PSRAM);
    if (pending) {
        memcpy(pending, data, length);
        pending_len = length;
    }
    return 1;
}

static int save(void *ctx, const uint8_t *data, size_t len)
{
    int *storage_ok = ctx;
    if (!*storage_ok) {
        return -1;
    }
    return identity_store_replace(IDENTITY_TRUST, data, len) == IDENTITY_OK ? 0 : -1;
}

int trust_pending(void)
{
    return pending != NULL;
}

void trust_step(nova_link *link, nova_link_state state, int quiet)
{
    uint8_t *bound_data = NULL;
    uint8_t *record = NULL;
    void *scratch = NULL;
    bound_record bound = {0};
    size_t bound_len = 0;
    size_t record_len = 0;
    int storage_ok = 1;
    char reply[512];
    if (state != NOVA_LINK_CONNECTED) {
        clear_pending();
        return;
    }
    if (!pending || !quiet || nova_link_accepted_minor(link) < 17) {
        return;
    }
    bound_data = heap_caps_malloc(BOUND_CAP, PSRAM);
    record = heap_caps_malloc(NOVA_TRUST_RECORD_MAX, PSRAM);
    scratch = heap_caps_malloc(NOVA_TRUST_SCRATCH_SIZE, PSRAM);
    if (!bound_data || !record || !scratch) {
        free(scratch);
        free(record);
        free(bound_data);
        return;
    }
    if (identity_store_load(RECORD_BOUND, bound_data, BOUND_CAP, &bound_len) != IDENTITY_OK ||
        !bound_record_decode(&bound, bound_data, bound_len)) {
        static const uint8_t unavailable = 0;
        bound.ca = (bound_slice){&unavailable, 1};
        storage_ok = 0;
    } else {
        int loaded = identity_store_load(IDENTITY_TRUST, record, NOVA_TRUST_RECORD_MAX,
            &record_len);
        if (loaded != IDENTITY_OK) {
            storage_ok = loaded == IDENTITY_ABSENT || loaded == IDENTITY_CORRUPT;
            record_len = 0;
        }
    }
    int64_t now = (int64_t)time(NULL);
    nova_env_t env = {0};
    env.now_ms = now > 0 ? (uint64_t)now * 1000 : 0;
    env.node = nova_net_node();
    esp_fill_random(env.random, sizeof(env.random));
    int n = nova_trust_message((const char *)pending, pending_len, bound.ca.data, bound.ca.length,
        record, record_len, storage_ok, now, &env, save, &storage_ok, scratch,
        NOVA_TRUST_SCRATCH_SIZE,
        reply, sizeof(reply));
    if (n > 0) {
        (void)nova_link_send(link, NOVA_WS_TEXT, (const uint8_t *)reply, (size_t)n);
    }
    free(scratch);
    free(record);
    free(bound_data);
    clear_pending();
}
