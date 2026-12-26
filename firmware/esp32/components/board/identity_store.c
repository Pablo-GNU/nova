#include "identity_store.h"
#include <stdlib.h>
#include <stdatomic.h>
#include <string.h>
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "nvs.h"
#include "nvs_flash.h"
#include "ui/record.h"

#define RECORD_MAX 65536u

static const char *record_name(unsigned type)
{
    if (type == RECORD_KEY) return "key";
    if (type == RECORD_BOUND) return "bound";
    if (type == IDENTITY_PENDING) return "pending";
    if (type == IDENTITY_TRUST) return "trust";
    return NULL;
}

static unsigned encoded_type(unsigned type)
{
    return type == IDENTITY_PENDING || type == IDENTITY_TRUST ? RECORD_BOUND : type;
}

static size_t blob_entries(size_t size)
{
    /* Blob data entries hold 32 bytes; allow two metadata entries per page and one index. */
    return (size + 31) / 32 + 2 * ((size + 3999) / 4000) + 1;
}

static int trust_space(size_t length)
{
    nvs_stats_t stats;
    return nvs_get_stats(NULL, &stats) == ESP_OK &&
        stats.available_entries >= blob_entries(length + RECORD_HEADER_SIZE) +
            2 * blob_entries(IDENTITY_RENEW_LIMIT + RECORD_HEADER_SIZE);
}

static void log_stats(void)
{
    nvs_stats_t stats;
    if (nvs_get_stats(NULL, &stats) == ESP_OK) {
        ESP_LOGI("identity", "NVS entries used=%u free=%u", (unsigned)stats.used_entries,
                 (unsigned)stats.free_entries);
    }
}

static void log_boot_stats(void)
{
    static atomic_flag logged = ATOMIC_FLAG_INIT;
    if (!atomic_flag_test_and_set(&logged)) {
        log_stats();
    }
}

static void clear(void *data, size_t size)
{
    volatile uint8_t *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

int identity_store_load(unsigned type, uint8_t *out, size_t capacity, size_t *length)
{
    const char *name = record_name(type);
    nvs_handle_t handle;
    size_t size = 0;
    size_t blob_capacity = 0;
    uint8_t *blob = NULL;
    const uint8_t *payload = NULL;
    size_t payload_size = 0;
    int result = IDENTITY_ERROR;
    if (!name || !out || !length) return IDENTITY_ERROR;
    log_boot_stats();
    *length = 0;
    esp_err_t error = nvs_open("identity", NVS_READONLY, &handle);
    if (error == ESP_ERR_NVS_NOT_FOUND) return IDENTITY_ABSENT;
    if (error != ESP_OK) return IDENTITY_ERROR;
    error = nvs_get_blob(handle, name, NULL, &size);
    if (error == ESP_ERR_NVS_NOT_FOUND) {
        result = IDENTITY_ABSENT;
    } else if (error == ESP_OK) {
        if (size < RECORD_HEADER_SIZE || size > RECORD_MAX ||
            (type == IDENTITY_TRUST && size > IDENTITY_TRUST_LIMIT + RECORD_HEADER_SIZE)) {
            result = type == IDENTITY_TRUST ? IDENTITY_CORRUPT : IDENTITY_ERROR;
        } else {
            blob_capacity = size;
            blob = heap_caps_malloc(blob_capacity, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
            if (blob && nvs_get_blob(handle, name, blob, &size) == ESP_OK) {
                if (!record_decode(blob, size, encoded_type(type), &payload, &payload_size)) {
                    result = type == IDENTITY_TRUST ? IDENTITY_CORRUPT : IDENTITY_ERROR;
                } else if (payload_size <= capacity) {
                    memcpy(out, payload, payload_size);
                    *length = payload_size;
                    result = IDENTITY_OK;
                }
            }
        }
    }
    if (blob) {
        clear(blob, blob_capacity);
        free(blob);
    }
    nvs_close(handle);
    return result;
}

int identity_store_create(unsigned type, const uint8_t *payload, size_t length)
{
    const char *name = record_name(type);
    nvs_handle_t handle;
    uint8_t *blob = NULL;
    uint8_t *verify = NULL;
    size_t size;
    size_t read_size;
    int result = IDENTITY_ERROR;
    if (!name || !payload || !length || length > RECORD_MAX - RECORD_HEADER_SIZE ||
        (type == IDENTITY_TRUST && (length > IDENTITY_TRUST_LIMIT || !trust_space(length)))) {
        return result;
    }
    size = length + RECORD_HEADER_SIZE;
    blob = heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    verify = heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!blob || !verify || !record_encode(blob, size, encoded_type(type), payload, length)) {
        goto done;
    }
    if (nvs_open("identity", NVS_READWRITE, &handle) != ESP_OK) goto done;
    read_size = 0;
    esp_err_t error = nvs_get_blob(handle, name, NULL, &read_size);
    if (error == ESP_OK) {
        result = IDENTITY_EXISTS;
    } else if (error == ESP_ERR_NVS_NOT_FOUND) {
        error = nvs_set_blob(handle, name, blob, size);
        if (error == ESP_OK) error = nvs_commit(handle);
        read_size = size;
        if (error == ESP_OK) error = nvs_get_blob(handle, name, verify, &read_size);
        if (error == ESP_OK && read_size == size && !memcmp(blob, verify, size)) {
            result = IDENTITY_OK;
        }
    }
    nvs_close(handle);
done:
    if (blob) {
        clear(blob, size);
        free(blob);
    }
    if (verify) {
        clear(verify, size);
        free(verify);
    }
    return result;
}

int identity_store_replace(unsigned type, const uint8_t *payload, size_t length)
{
    if ((type != RECORD_BOUND && type != IDENTITY_PENDING && type != IDENTITY_TRUST) ||
        !payload || !length ||
        (type == IDENTITY_TRUST ? length > IDENTITY_TRUST_LIMIT || !trust_space(length) :
            length > IDENTITY_RENEW_LIMIT)) {
        return IDENTITY_ERROR;
    }
    size_t size = length + RECORD_HEADER_SIZE;
    uint8_t *blob = heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!blob) {
        return IDENTITY_ERROR;
    }
    int result = IDENTITY_ERROR;
    nvs_handle_t handle;
    if (record_encode(blob, size, encoded_type(type), payload, length) &&
        nvs_open("identity", NVS_READWRITE, &handle) == ESP_OK) {
        esp_err_t error = nvs_set_blob(handle, record_name(type), blob, size);
        if (error == ESP_OK) {
            error = nvs_commit(handle);
        }
        nvs_close(handle);
        if (error == ESP_OK) {
            result = IDENTITY_OK;
        }
        log_stats();
    }
    clear(blob, size);
    free(blob);
    return result;
}

int identity_store_erase(unsigned type)
{
    if (type != IDENTITY_PENDING && type != IDENTITY_TRUST) {
        return IDENTITY_ERROR;
    }
    nvs_handle_t handle;
    if (nvs_open("identity", NVS_READWRITE, &handle) != ESP_OK) {
        return IDENTITY_ERROR;
    }
    esp_err_t error = nvs_erase_key(handle, record_name(type));
    if (error == ESP_ERR_NVS_NOT_FOUND) {
        error = ESP_OK;
    } else if (error == ESP_OK) {
        error = nvs_commit(handle);
    }
    nvs_close(handle);
    return error == ESP_OK ? IDENTITY_OK : IDENTITY_ERROR;
}
