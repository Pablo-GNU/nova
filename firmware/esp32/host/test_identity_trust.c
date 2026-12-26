#include "identity_store.h"
#include "nvs.h"
#include "ui/record.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static uint8_t stored[27000], staged[27000];
static size_t stored_len, staged_len, free_entries = 2000;
static int fail_write, fail_read, fail_heap;

void *host_heap_caps_malloc(size_t size)
{
    return fail_heap ? NULL : malloc(size);
}

esp_err_t nvs_open(const char *name, int mode, nvs_handle_t *handle)
{
    (void)name;
    (void)mode;
    *handle = 1;
    return ESP_OK;
}
void nvs_close(nvs_handle_t handle)
{
    (void)handle;
}
esp_err_t nvs_get_stats(const char *partition, nvs_stats_t *stats)
{
    (void)partition;
    memset(stats, 0, sizeof(*stats));
    stats->free_entries = free_entries;
    stats->available_entries = free_entries > 126 ? free_entries - 126 : 0;
    return ESP_OK;
}
esp_err_t nvs_get_blob(nvs_handle_t handle, const char *name, void *out, size_t *length)
{
    (void)handle;
    assert(!strcmp(name, "trust"));
    if (!stored_len) {
        return ESP_ERR_NVS_NOT_FOUND;
    }
    if (out) {
        if (fail_read) {
            return ESP_ERR_NO_MEM;
        }
        assert(*length >= stored_len);
        memcpy(out, stored, stored_len);
    }
    *length = stored_len;
    return ESP_OK;
}
esp_err_t nvs_set_blob(nvs_handle_t handle, const char *name, const void *data, size_t length)
{
    (void)handle;
    assert(!strcmp(name, "trust"));
    if (fail_write) {
        return ESP_ERR_NO_MEM;
    }
    assert(length <= sizeof(staged));
    memcpy(staged, data, length);
    staged_len = length;
    return ESP_OK;
}
esp_err_t nvs_commit(nvs_handle_t handle)
{
    (void)handle;
    memcpy(stored, staged, staged_len);
    stored_len = staged_len;
    return ESP_OK;
}
esp_err_t nvs_erase_key(nvs_handle_t handle, const char *name)
{
    (void)handle;
    assert(!strcmp(name, "trust"));
    staged_len = 0;
    return ESP_OK;
}

int main(void)
{
    const uint8_t old[] = {1, 2, 3};
    const uint8_t replacement[] = {4, 5, 6};
    uint8_t out[16];
    size_t len;
    assert(identity_store_replace(IDENTITY_TRUST, old, sizeof(old)) == IDENTITY_OK);
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_OK);
    assert(len == sizeof(old) && !memcmp(out, old, len));
    free_entries = 1;
    assert(identity_store_replace(IDENTITY_TRUST, replacement, sizeof(replacement)) ==
        IDENTITY_ERROR);
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_OK);
    assert(len == sizeof(old) && !memcmp(out, old, len));
    free_entries = 2000;
    fail_write = 1;
    assert(identity_store_replace(IDENTITY_TRUST, replacement, sizeof(replacement)) ==
        IDENTITY_ERROR);
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_OK);
    assert(len == sizeof(old) && !memcmp(out, old, len));
    fail_write = 0;
    free_entries = 1277;
    assert(identity_store_replace(IDENTITY_TRUST, replacement, sizeof(replacement)) ==
        IDENTITY_ERROR);
    free_entries = 1278;
    assert(identity_store_replace(IDENTITY_TRUST, replacement, sizeof(replacement)) ==
        IDENTITY_OK);
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_OK);
    assert(len == sizeof(replacement) && !memcmp(out, replacement, len));
    fail_heap = 1;
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_ERROR);
    fail_heap = 0;
    fail_read = 1;
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_ERROR);
    fail_read = 0;
    stored[0] ^= 1;
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_CORRUPT);
    stored[0] ^= 1;
    size_t saved_len = stored_len;
    stored_len = 8;
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_CORRUPT);
    stored_len = saved_len;
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_OK);
    assert(identity_store_erase(IDENTITY_TRUST) == IDENTITY_OK);
    assert(identity_store_load(IDENTITY_TRUST, out, sizeof(out), &len) == IDENTITY_ABSENT);
    puts("identity trust storage tests passed");
    return 0;
}
