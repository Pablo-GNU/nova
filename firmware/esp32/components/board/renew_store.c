#include "renew_store.h"

#include <stdlib.h>
#include <string.h>

#include "esp_heap_caps.h"
#include "identity_store.h"
#include "ui/bound_record.h"
#include "ui/record.h"

#define PSRAM (MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT)
#define RECORD_CAPACITY 65536u

struct renew_store {
    uint8_t *data;
    nova_bundle bundle;
    char node[BOUND_MAX_TEXT + 1];
    char addresses[BOUND_MAX_ADDRS][BOUND_MAX_TEXT + 1];
    char *address_ptrs[BOUND_MAX_ADDRS];
};

static void clear_record(renew_store *store)
{
    free(store->data);
    store->data = NULL;
    memset(&store->bundle, 0, sizeof(store->bundle));
}

renew_store *renew_store_new(void)
{
    return heap_caps_calloc(1, sizeof(renew_store), PSRAM);
}

void renew_store_free(renew_store *store)
{
    if (store) {
        clear_record(store);
        free(store);
    }
}

static int copy_text(char *dst, bound_slice text)
{
    if (!text.data || !text.length || text.length > BOUND_MAX_TEXT ||
        memchr(text.data, 0, text.length)) {
        return -1;
    }
    memcpy(dst, text.data, text.length);
    dst[text.length] = 0;
    return 0;
}

static unsigned slot_type(int slot)
{
    return slot == NOVA_RENEWER_BOUND ? RECORD_BOUND : IDENTITY_PENDING;
}

int renew_store_load(void *ctx, int slot, const nova_bundle **record)
{
    renew_store *store = ctx;
    if (!store || !record || (slot != NOVA_RENEWER_BOUND && slot != NOVA_RENEWER_PENDING)) {
        return -1;
    }
    *record = NULL;
    clear_record(store);
    store->data = heap_caps_malloc(RECORD_CAPACITY, PSRAM);
    if (!store->data) {
        return -1;
    }
    size_t length = 0;
    int result = identity_store_load(slot_type(slot), store->data, RECORD_CAPACITY, &length);
    if (result != IDENTITY_OK) {
        clear_record(store);
        return result == IDENTITY_ABSENT ? 0 : -1;
    }
    bound_record decoded = {0};
    if (!bound_record_decode(&decoded, store->data, length) ||
        copy_text(store->node, decoded.node)) {
        clear_record(store);
        return -1;
    }
    for (size_t i = 0; i < decoded.count; i++) {
        if (copy_text(store->addresses[i], decoded.addresses[i])) {
            clear_record(store);
            return -1;
        }
        store->address_ptrs[i] = store->addresses[i];
    }
    store->bundle.node_id = store->node;
    store->bundle.core_addrs = store->address_ptrs;
    store->bundle.core_addrs_count = decoded.count;
    store->bundle.ca_cert = (uint8_t *)decoded.ca.data;
    store->bundle.ca_cert_len = decoded.ca.length;
    store->bundle.client_cert = (uint8_t *)decoded.certificate.data;
    store->bundle.client_cert_len = decoded.certificate.length;
    *record = &store->bundle;
    return 1;
}

int renew_store_save(void *ctx, int slot, const nova_bundle *bundle)
{
    renew_store *store = ctx;
    if (!store || !bundle || (slot != NOVA_RENEWER_BOUND && slot != NOVA_RENEWER_PENDING) ||
        !bundle->node_id || !bundle->core_addrs || !bundle->core_addrs_count ||
        bundle->core_addrs_count > BOUND_MAX_ADDRS) {
        return -1;
    }
    uint8_t *data = heap_caps_malloc(IDENTITY_RENEW_LIMIT, PSRAM);
    if (!data) {
        return -1;
    }
    bound_record record = {0};
    record.node = (bound_slice){(const uint8_t *)bundle->node_id,
                                strnlen(bundle->node_id, BOUND_MAX_TEXT + 1)};
    record.count = bundle->core_addrs_count;
    for (size_t i = 0; i < record.count; i++) {
        if (!bundle->core_addrs[i]) {
            free(data);
            return -1;
        }
        record.addresses[i] = (bound_slice){(const uint8_t *)bundle->core_addrs[i],
            strnlen(bundle->core_addrs[i], BOUND_MAX_TEXT + 1)};
    }
    record.ca = (bound_slice){bundle->ca_cert, bundle->ca_cert_len};
    record.certificate = (bound_slice){bundle->client_cert, bundle->client_cert_len};
    size_t length = bound_record_encode(data, IDENTITY_RENEW_LIMIT, &record);
    int result = length && identity_store_replace(slot_type(slot), data, length) == IDENTITY_OK;
    free(data);
    clear_record(store);
    return result ? 0 : -1;
}

int renew_store_erase(void *ctx, int slot)
{
    renew_store *store = ctx;
    if (!store || slot != NOVA_RENEWER_PENDING) {
        return -1;
    }
    clear_record(store);
    return identity_store_erase(IDENTITY_PENDING) == IDENTITY_OK ? 0 : -1;
}
