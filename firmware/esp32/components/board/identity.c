#include "identity.h"
#include "identity_store.h"
#include "ui/record.h"
#include <string.h>
#include <stdlib.h>
#include "esp_heap_caps.h"

static void clear(void *data, size_t size)
{
    volatile uint8_t *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

int identity_load(uint8_t *key, size_t capacity, size_t *length,
                  char fingerprint[NOVA_FINGERPRINT_SIZE])
{
    if (!key || !length || !fingerprint || capacity < NOVA_IDENTITY_KEY_DER_MAX) {
        return IDENTITY_ERROR;
    }
    int result = identity_store_load(RECORD_KEY, key, capacity, length);
    if (result == IDENTITY_ABSENT) return result;
    if (result != IDENTITY_OK || nova_identity_fingerprint(key, *length, fingerprint) != 0) {
        clear(key, capacity);
        *length = 0;
        fingerprint[0] = 0;
        return IDENTITY_ERROR;
    }
    return IDENTITY_OK;
}

int identity_create(WC_RNG *rng, uint8_t *key, size_t capacity, size_t *length,
                    char fingerprint[NOVA_FINGERPRINT_SIZE])
{
    if (!rng || !key || !length || !fingerprint || capacity < NOVA_IDENTITY_KEY_DER_MAX) {
        return IDENTITY_ERROR;
    }
    uint8_t *generated = heap_caps_malloc(NOVA_IDENTITY_KEY_DER_MAX,
                                           MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!generated) return IDENTITY_ERROR;
    size_t generated_len = 0;
    int result = IDENTITY_ERROR;
    if (nova_identity_generate(rng, generated, NOVA_IDENTITY_KEY_DER_MAX, &generated_len) == 0 &&
        identity_store_create(RECORD_KEY, generated, generated_len) == IDENTITY_OK &&
        identity_load(key, capacity, length, fingerprint) == IDENTITY_OK &&
        *length == generated_len && !memcmp(key, generated, generated_len)) {
        result = IDENTITY_OK;
    }
    clear(generated, NOVA_IDENTITY_KEY_DER_MAX);
    free(generated);
    if (result != IDENTITY_OK) {
        clear(key, capacity);
        *length = 0;
        fingerprint[0] = 0;
    }
    return result;
}
