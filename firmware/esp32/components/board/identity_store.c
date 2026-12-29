#include "identity_store.h"
#include <stdlib.h>
#include <stdatomic.h>
#include <string.h>
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "nvs.h"
#include "nvs_flash.h"
#include "ui/record.h"
#ifndef HOST_HEAP_TEST
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
static StaticSemaphore_t trust_mutex_buffer;
static SemaphoreHandle_t trust_mutex;
#define TRUST_LOCK() xSemaphoreTake(trust_mutex, portMAX_DELAY)
#define TRUST_UNLOCK() xSemaphoreGive(trust_mutex)
#else
#define TRUST_LOCK() ((void)0)
#define TRUST_UNLOCK() ((void)0)
#endif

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

static int trust_state = IDENTITY_ERROR;

static int trust_init(void)
{
    TRUST_LOCK();
    if (trust_state == IDENTITY_ERROR) {
        esp_err_t error = nvs_flash_init_partition("trust");
        if (error == ESP_ERR_NVS_NO_FREE_PAGES || error == ESP_ERR_NVS_NEW_VERSION_FOUND) {
            error = nvs_flash_erase_partition("trust");
            if (error == ESP_OK) {
                error = nvs_flash_init_partition("trust");
            }
        }
        if (error == ESP_OK) {
            trust_state = IDENTITY_OK;
        } else if (error == ESP_ERR_NOT_FOUND || error == ESP_ERR_NVS_PART_NOT_FOUND) {
            ESP_LOGW("identity", "Trust partition missing; updates unavailable");
            trust_state = IDENTITY_PARTITION_ABSENT;
        } else {
            ESP_LOGW("identity", "Trust partition initialization failed: %d", (int)error);
        }
    }
    int state = trust_state;
    TRUST_UNLOCK();
    return state;
}

static void migrate_trust(void)
{
    nvs_handle_t old, dest;
    size_t size = 0, target = 0;
    uint8_t *data = NULL, *check = NULL;
    if (nvs_open("identity", NVS_READWRITE, &old) != ESP_OK) {
        return;
    }
    if (nvs_open_from_partition("trust", "identity", NVS_READWRITE, &dest) != ESP_OK) {
        nvs_close(old);
        return;
    }
    if (nvs_get_blob(old, "trust", NULL, &size) != ESP_OK || !size ||
        size > IDENTITY_TRUST_LIMIT + RECORD_HEADER_SIZE) {
        goto done;
    }
    data = heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    check = heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!data || !check || nvs_get_blob(old, "trust", data, &size) != ESP_OK) {
        goto done;
    }
    esp_err_t error = nvs_get_blob(dest, "trust", NULL, &target);
    if (error == ESP_ERR_NVS_NOT_FOUND) {
        error = nvs_set_blob(dest, "trust", data, size);
        if (error == ESP_OK) {
            error = nvs_commit(dest);
        }
        target = size;
    }
    if (error == ESP_OK && target == size &&
        nvs_get_blob(dest, "trust", check, &target) == ESP_OK && target == size &&
        !memcmp(data, check, size) && nvs_erase_key(old, "trust") == ESP_OK) {
        (void)nvs_commit(old);
    }
done:
    free(check);
    free(data);
    nvs_close(dest);
    nvs_close(old);
}

void identity_store_init(void)
{
#ifndef HOST_HEAP_TEST
    trust_mutex = xSemaphoreCreateMutexStatic(&trust_mutex_buffer);
#endif
    trust_state = IDENTITY_ERROR;
    if (trust_init() == IDENTITY_OK) {
        migrate_trust();
    }
}

static esp_err_t open_record(unsigned type, int mode, nvs_handle_t *handle)
{
    if (type == IDENTITY_TRUST) {
        return nvs_open_from_partition("trust", "identity", mode, handle);
    }
    return nvs_open("identity", mode, handle);
}

static int trust_space(size_t length)
{
    nvs_stats_t stats;
    return trust_init() == IDENTITY_OK && nvs_get_stats("trust", &stats) == ESP_OK &&
        stats.available_entries >= blob_entries(length + RECORD_HEADER_SIZE);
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
    int init = type == IDENTITY_TRUST ? trust_init() : IDENTITY_OK;
    int opened = 0;
    esp_err_t error = init != IDENTITY_OK ? ESP_ERR_NVS_NOT_FOUND :
        open_record(type, NVS_READONLY, &handle);
    if (error == ESP_OK) {
        opened = 1;
        error = nvs_get_blob(handle, name, NULL, &size);
        if (error == ESP_ERR_NVS_NOT_FOUND && type == IDENTITY_TRUST) {
            nvs_close(handle);
            opened = 0;
        }
    }
    if (error == ESP_ERR_NVS_NOT_FOUND && type == IDENTITY_TRUST) {
        error = nvs_open("identity", NVS_READONLY, &handle);
        if (error == ESP_OK) {
            opened = 1;
            error = nvs_get_blob(handle, name, NULL, &size);
        }
    }
    if (error != ESP_OK) {
        if (opened) {
            nvs_close(handle);
        }
        if (error != ESP_ERR_NVS_NOT_FOUND) {
            return IDENTITY_ERROR;
        }
        return init == IDENTITY_OK ? IDENTITY_ABSENT : init;
    }
    if (error == ESP_ERR_NVS_NOT_FOUND) {
        result = IDENTITY_ABSENT;
    } else if (error == ESP_OK) {
        if (size < RECORD_HEADER_SIZE || size > RECORD_MAX ||
            (type == IDENTITY_TRUST && size > IDENTITY_TRUST_LIMIT + RECORD_HEADER_SIZE)) {
            result = (type == IDENTITY_TRUST || type == RECORD_BOUND) ? IDENTITY_CORRUPT : IDENTITY_ERROR;
        } else {
            blob_capacity = size;
            blob = heap_caps_malloc(blob_capacity, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
            if (blob && nvs_get_blob(handle, name, blob, &size) == ESP_OK) {
                if (!record_decode(blob, size, encoded_type(type), &payload, &payload_size)) {
                    result = (type == IDENTITY_TRUST || type == RECORD_BOUND) ? IDENTITY_CORRUPT : IDENTITY_ERROR;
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
    if (open_record(type, NVS_READWRITE, &handle) != ESP_OK) goto done;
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
        open_record(type, NVS_READWRITE, &handle) == ESP_OK) {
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

/* Query the raw NVS entry, including malformed records, without loading secrets. */
static int raw_present(int partition, const char *name)
{
    nvs_handle_t handle;
    esp_err_t error = partition ? nvs_open_from_partition("trust", "identity", NVS_READONLY, &handle) :
        nvs_open("identity", NVS_READONLY, &handle);
    if (error == ESP_ERR_NVS_NOT_FOUND) return 0;
    if (error != ESP_OK) return -1;
    size_t size = 0;
    error = nvs_get_blob(handle, name, NULL, &size);
    nvs_close(handle);
    if (error == ESP_ERR_NVS_NOT_FOUND) return 0;
    if (error == ESP_OK || error == ESP_ERR_NVS_TYPE_MISMATCH) return 1;
    return -1;
}

int identity_store_present(unsigned type)
{
    const char *name = record_name(type);
    if (!name) return -1;
    int old = raw_present(0, name);
    if (type != IDENTITY_TRUST) return old;
    int init = trust_init();
    if (init == IDENTITY_ERROR) return -1;
    int current = init == IDENTITY_PARTITION_ABSENT ? 0 : raw_present(1, name);
    if (old < 0 || current < 0) return -1;
    return old || current;
}

int identity_store_erase(unsigned type)
{
    if (type != RECORD_KEY && type != RECORD_BOUND && type != IDENTITY_PENDING && type != IDENTITY_TRUST) {
        return IDENTITY_ERROR;
    }
    nvs_handle_t handle;
    if (type == IDENTITY_TRUST) {
        int init = trust_init();
        if (init == IDENTITY_ERROR) {
            return IDENTITY_ERROR;
        }
        if (init == IDENTITY_OK) {
            if (open_record(type, NVS_READWRITE, &handle) != ESP_OK) {
                return IDENTITY_ERROR;
            }
            esp_err_t error = nvs_erase_key(handle, "trust");
            if (error == ESP_OK) {
                error = nvs_commit(handle);
            }
            nvs_close(handle);
            if (error != ESP_OK && error != ESP_ERR_NVS_NOT_FOUND) {
                return IDENTITY_ERROR;
            }
        }
        if (nvs_open("identity", NVS_READWRITE, &handle) != ESP_OK) {
            return IDENTITY_ERROR;
        }
    } else if (open_record(type, NVS_READWRITE, &handle) != ESP_OK) {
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
