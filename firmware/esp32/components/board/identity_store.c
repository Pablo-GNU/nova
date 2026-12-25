#include "identity_store.h"
#include <stdlib.h>
#include <string.h>
#include "esp_heap_caps.h"
#include "nvs.h"
#include "ui/record.h"

#define RECORD_MAX 65536u

static const char *record_name(unsigned type)
{
    if (type == RECORD_KEY) return "key";
    if (type == RECORD_BOUND) return "bound";
    return NULL;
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
    uint8_t *blob = NULL;
    const uint8_t *payload = NULL;
    size_t payload_size = 0;
    int result = IDENTITY_ERROR;
    if (!name || !out || !length) return IDENTITY_ERROR;
    *length = 0;
    esp_err_t error = nvs_open("identity", NVS_READONLY, &handle);
    if (error == ESP_ERR_NVS_NOT_FOUND) return IDENTITY_ABSENT;
    if (error != ESP_OK) return IDENTITY_ERROR;
    error = nvs_get_blob(handle, name, NULL, &size);
    if (error == ESP_ERR_NVS_NOT_FOUND) {
        result = IDENTITY_ABSENT;
    } else if (error == ESP_OK && size >= RECORD_HEADER_SIZE && size <= RECORD_MAX) {
        blob = heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
        if (blob && nvs_get_blob(handle, name, blob, &size) == ESP_OK &&
            record_decode(blob, size, type, &payload, &payload_size) && payload_size <= capacity) {
            memcpy(out, payload, payload_size);
            *length = payload_size;
            result = IDENTITY_OK;
        }
    }
    if (blob) {
        clear(blob, size);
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
    if (!name || !payload || !length || length > RECORD_MAX - RECORD_HEADER_SIZE) return result;
    size = length + RECORD_HEADER_SIZE;
    blob = heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    verify = heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!blob || !verify || !record_encode(blob, size, type, payload, length)) goto done;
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
