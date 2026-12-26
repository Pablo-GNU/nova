#include "identity_store.h"
#include "nvs.h"
#include "trust_cache.h"
#include "ui/record.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define BLOB_CAP 27000

typedef struct {
    uint8_t bytes[BLOB_CAP];
    size_t len;
} blob;

/* A blob uses ceil(bytes/32) data entries, one index, and one chunk header
 * per chunk of at most 4000 bytes. One entry per partition is a namespace. */
static size_t entries(size_t len)
{
    return len ? (len + 31) / 32 + (len + 3999) / 4000 + 1 : 0;
}

static blob partitions[2][4], staged;
static int staged_partition, staged_slot, staged_valid;
static int fail_write, fail_read, fail_heap, fail_erase;
static esp_err_t init_error;
static int init_once, erase_count;
static unsigned write_calls, erase_calls;

static int slot(const char *name)
{
    if (!strcmp(name, "key")) return 0;
    if (!strcmp(name, "bound")) return 1;
    if (!strcmp(name, "pending")) return 2;
    assert(!strcmp(name, "trust"));
    return 3;
}

static size_t used(int partition)
{
    size_t count = 1;
    for (size_t i = 0; i < 4; i++) {
        count += entries(partitions[partition][i].len);
    }
    return count;
}

void *host_heap_caps_malloc(size_t size)
{
    return fail_heap ? NULL : malloc(size);
}

esp_err_t nvs_open(const char *name, int mode, nvs_handle_t *handle)
{
    assert(!strcmp(name, "identity"));
    (void)mode;
    *handle = 0;
    return ESP_OK;
}

esp_err_t nvs_open_from_partition(const char *partition, const char *name, int mode,
    nvs_handle_t *handle)
{
    assert(!strcmp(partition, "trust") && !strcmp(name, "identity"));
    (void)mode;
    *handle = 1;
    return ESP_OK;
}

esp_err_t nvs_flash_init_partition(const char *partition)
{
    assert(!strcmp(partition, "trust"));
    esp_err_t result = init_error;
    if (init_once) {
        init_error = ESP_OK;
        init_once = 0;
    }
    return result;
}

esp_err_t nvs_flash_erase_partition(const char *partition)
{
    assert(!strcmp(partition, "trust"));
    erase_count++;
    memset(partitions[1], 0, sizeof(partitions[1]));
    return ESP_OK;
}

void nvs_close(nvs_handle_t handle)
{
    (void)handle;
}

esp_err_t nvs_get_stats(const char *partition, nvs_stats_t *stats)
{
    int index = partition && !strcmp(partition, "trust");
    size_t capacity = (index ? 31 : 18) * 126;
    memset(stats, 0, sizeof(*stats));
    stats->total_entries = capacity;
    stats->used_entries = used(index);
    stats->available_entries = capacity - stats->used_entries;
    stats->free_entries = stats->available_entries;
    return ESP_OK;
}

esp_err_t nvs_get_blob(nvs_handle_t handle, const char *name, void *out, size_t *length)
{
    blob *value = &partitions[handle][slot(name)];
    if (!value->len) {
        return ESP_ERR_NVS_NOT_FOUND;
    }
    if (out) {
        if (fail_read) {
            return ESP_ERR_NO_MEM;
        }
        assert(*length >= value->len);
        memcpy(out, value->bytes, value->len);
    }
    *length = value->len;
    return ESP_OK;
}

esp_err_t nvs_set_blob(nvs_handle_t handle, const char *name, const void *data, size_t length)
{
    write_calls++;
    size_t capacity = (handle ? 31 : 18) * 126;
    if (fail_write || length > BLOB_CAP || used(handle) + entries(length) > capacity) {
        return ESP_ERR_NO_MEM;
    }
    memcpy(staged.bytes, data, length);
    staged.len = length;
    staged_partition = handle;
    staged_slot = slot(name);
    staged_valid = 1;
    return ESP_OK;
}

esp_err_t nvs_commit(nvs_handle_t handle)
{
    if (staged_valid) {
        assert(staged_partition == handle);
        partitions[handle][staged_slot] = staged;
        staged_valid = 0;
    }
    return ESP_OK;
}

esp_err_t nvs_erase_key(nvs_handle_t handle, const char *name)
{
    erase_calls++;
    int index = slot(name);
    if (!handle && index == 3 && fail_erase) {
        return ESP_ERR_NO_MEM;
    }
    if (!partitions[handle][index].len) {
        return ESP_ERR_NVS_NOT_FOUND;
    }
    staged.len = 0;
    staged_partition = handle;
    staged_slot = index;
    staged_valid = 1;
    return ESP_OK;
}

static void absent_partition_dial_and_pair(void)
{
    static char line[66000];
    static uint8_t record[NOVA_TRUST_RECORD_MAX], cache[NOVA_TRUST_RECORD_MAX];
    static uint8_t scratch[NOVA_TRUST_RECORD_MAX], bound[1024], loaded[1024];
    uint8_t *fixture[6];
    size_t sizes[6], record_len = 0, cached_len = 0, count = 0, loaded_len = 0;
    long long now;
    FILE *f = fopen("build/trust-cases.txt", "r");
    assert(f && fscanf(f, "%lld\n", &now) == 1);
    for (size_t i = 0; i < 6; i++) {
        assert(fgets(line, sizeof(line), f));
        sizes[i] = (strlen(line) - 1) / 2;
        fixture[i] = malloc(sizes[i]);
        assert(fixture[i]);
        for (size_t j = 0; j < sizes[i]; j++) {
            unsigned value;
            assert(sscanf(line + 2 * j, "%2x", &value) == 1);
            fixture[i][j] = (uint8_t)value;
        }
    }
    assert(fclose(f) == 0);
    assert(nova_trust_record_build(record, sizeof(record), &record_len, fixture[0], sizes[0],
        fixture[1], sizes[1], fixture[5], sizes[5]) == 0);
    assert(record_encode(partitions[0][3].bytes, BLOB_CAP, RECORD_BOUND, record, record_len));
    partitions[0][3].len = record_len + RECORD_HEADER_SIZE;
    init_error = ESP_ERR_NOT_FOUND;
    identity_store_init();
    assert(trust_cache_refresh(cache, sizeof(cache), &cached_len, scratch,
        identity_store_load) == IDENTITY_OK);
    nova_trust_anchor anchors[3];
    assert(trust_cache_select(fixture[0], sizes[0], cache, cached_len, now, NULL, 0,
        anchors, &count, nova_trust_anchors) == 0);
    assert(count == 2 && anchors[0].len == sizes[0] && anchors[1].len == sizes[1]);
    assert(!memcmp(anchors[0].der, fixture[0], sizes[0]));
    assert(!memcmp(anchors[1].der, fixture[1], sizes[1]));

    /* Pairing calls these three storage operations after validating its bundle. */
    partitions[0][1].len = 0;
    memset(bound, 0x7d, sizeof(bound));
    assert(identity_store_replace(IDENTITY_PENDING, bound, sizeof(bound)) == IDENTITY_OK);
    assert(identity_store_erase(IDENTITY_PENDING) == IDENTITY_OK);
    assert(identity_store_erase(IDENTITY_TRUST) == IDENTITY_OK);
    assert(identity_store_create(RECORD_BOUND, bound, sizeof(bound)) == IDENTITY_OK);
    assert(identity_store_load(IDENTITY_TRUST, record, sizeof(record), &record_len) ==
        IDENTITY_PARTITION_ABSENT);
    assert(identity_store_load(RECORD_BOUND, loaded, sizeof(loaded), &loaded_len) == IDENTITY_OK);
    assert(loaded_len == sizeof(bound) && !memcmp(loaded, bound, loaded_len));
    for (size_t i = 0; i < 6; i++) {
        free(fixture[i]);
    }
}

int main(void)
{
    static uint8_t full[19581], replacement[19581], identity[7460 + 7530], verify[19581];
    static uint8_t key[7520];
    size_t len = 0;
    memset(full, 0x5a, sizeof(full));
    assert(record_encode(partitions[0][3].bytes, BLOB_CAP, RECORD_BOUND, full, sizeof(full)));
    partitions[0][3].len = sizeof(full) + RECORD_HEADER_SIZE;
    fail_write = 1;
    identity_store_init();
    assert(partitions[0][3].len && !partitions[1][3].len);
    fail_write = 0;
    fail_erase = 1;
    identity_store_init();
    assert(partitions[0][3].len && partitions[1][3].len);
    fail_erase = 0;
    identity_store_init();
    assert(!partitions[0][3].len && partitions[1][3].len);
    memset(replacement, 0x6b, sizeof(replacement));
    assert(record_encode(partitions[0][3].bytes, BLOB_CAP, RECORD_BOUND, replacement,
        sizeof(replacement)));
    partitions[0][3].len = sizeof(replacement) + RECORD_HEADER_SIZE;
    identity_store_init();
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_OK);
    assert(len == sizeof(full) && !memcmp(full, verify, len) && partitions[0][3].len);
    assert(identity_store_erase(IDENTITY_TRUST) == IDENTITY_OK);
    memset(replacement, 0x6b, sizeof(replacement));
    memset(identity, 0xa5, sizeof(identity));
    memset(key, 0x7c, sizeof(key));
    assert(identity_store_create(RECORD_KEY, key, sizeof(key)) == IDENTITY_OK);
    assert(identity_store_replace(IDENTITY_TRUST, full, sizeof(full)) == IDENTITY_OK);
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_OK);
    assert(len == sizeof(full) && !memcmp(full, verify, len));
    assert(identity_store_replace(IDENTITY_TRUST, replacement, sizeof(replacement)) == IDENTITY_OK);
    partitions[1][3].bytes[0] ^= 1;
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_CORRUPT);
    assert(identity_store_replace(IDENTITY_TRUST, full, sizeof(full)) == IDENTITY_OK);
    fail_write = 1;
    assert(identity_store_replace(IDENTITY_TRUST, replacement, sizeof(replacement)) ==
        IDENTITY_ERROR);
    fail_write = 0;
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_OK);
    assert(len == sizeof(full) && !memcmp(full, verify, len));
    assert(identity_store_replace(RECORD_BOUND, identity, sizeof(identity)) == IDENTITY_OK);
    assert(identity_store_replace(IDENTITY_PENDING, identity, sizeof(identity)) == IDENTITY_OK);
    assert(identity_store_replace(RECORD_BOUND, identity, sizeof(identity)) == IDENTITY_OK);
    assert(identity_store_erase(IDENTITY_PENDING) == IDENTITY_OK);
    assert(identity_store_load(RECORD_BOUND, verify, sizeof(verify), &len) == IDENTITY_OK);
    assert(len == sizeof(identity) && !memcmp(identity, verify, len));
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_OK);
    assert(len == sizeof(full) && !memcmp(full, verify, len));
    fail_heap = 1;
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_ERROR);
    fail_heap = 0;
    fail_read = 1;
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_ERROR);
    fail_read = 0;
    assert(identity_store_erase(IDENTITY_TRUST) == IDENTITY_OK);
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_ABSENT);
    assert(record_encode(partitions[0][3].bytes, BLOB_CAP, RECORD_BOUND, full, sizeof(full)));
    partitions[0][3].len = sizeof(full) + RECORD_HEADER_SIZE;
    init_error = ESP_ERR_NOT_FOUND;
    identity_store_init();
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_OK);
    assert(len == sizeof(full) && !memcmp(full, verify, len));
    assert(identity_store_erase(IDENTITY_TRUST) == IDENTITY_OK);
    assert(!partitions[0][3].len);
    init_error = ESP_ERR_NVS_PART_NOT_FOUND;
    identity_store_init();
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) ==
        IDENTITY_PARTITION_ABSENT);
    assert(identity_store_replace(IDENTITY_TRUST, full, sizeof(full)) == IDENTITY_ERROR);
    assert(identity_store_erase(IDENTITY_TRUST) == IDENTITY_OK);
    assert(identity_store_load(RECORD_BOUND, verify, sizeof(verify), &len) == IDENTITY_OK);
    assert(len == sizeof(identity) && !memcmp(identity, verify, len));
    init_error = ESP_ERR_NVS_NO_FREE_PAGES;
    init_once = 1;
    identity_store_init();
    assert(erase_count == 1);
    assert(identity_store_replace(IDENTITY_TRUST, full, sizeof(full)) == IDENTITY_OK);
    init_error = ESP_ERR_NVS_NEW_VERSION_FOUND;
    init_once = 1;
    identity_store_init();
    assert(erase_count == 2);
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_ABSENT);
    assert(identity_store_load(RECORD_BOUND, verify, sizeof(verify), &len) == IDENTITY_OK);
    assert(len == sizeof(identity) && !memcmp(identity, verify, len));
    init_error = ESP_ERR_NO_MEM;
    identity_store_init();
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_ERROR);
    assert(record_encode(partitions[0][3].bytes, BLOB_CAP, RECORD_BOUND, full, sizeof(full)));
    partitions[0][3].len = sizeof(full) + RECORD_HEADER_SIZE;
    static blob before;
    before = partitions[0][3];
    unsigned writes_before = write_calls, erases_before = erase_calls;
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_OK);
    assert(len == sizeof(full) && !memcmp(full, verify, len));
    assert(identity_store_replace(IDENTITY_TRUST, replacement, sizeof(replacement)) ==
        IDENTITY_ERROR);
    assert(identity_store_erase(IDENTITY_TRUST) == IDENTITY_ERROR);
    assert(write_calls == writes_before && erase_calls == erases_before);
    assert(!memcmp(&partitions[0][3], &before, sizeof(before)));
    partitions[0][3].len = 0;
    assert(identity_store_load(IDENTITY_TRUST, verify, sizeof(verify), &len) == IDENTITY_ERROR);
    uint8_t retained[8] = "old", cache_scratch[8];
    size_t retained_len = 3;
    assert(trust_cache_refresh(retained, sizeof(retained), &retained_len, cache_scratch,
        identity_store_load) == IDENTITY_ERROR);
    assert(retained_len == 3 && !memcmp(retained, "old", 3));
    assert(write_calls == writes_before && erase_calls == erases_before);
    init_error = ESP_OK;
    assert(trust_cache_refresh(retained, sizeof(retained), &retained_len, cache_scratch,
        identity_store_load) == IDENTITY_ABSENT);
    assert(retained_len == 0);
    assert(erase_count == 2);
    absent_partition_dial_and_pair();
    puts("identity trust storage tests passed");
    return 0;
}
