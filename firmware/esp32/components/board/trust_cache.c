#include "trust_cache.h"
#include "identity_store.h"

#include <string.h>

int trust_cache_refresh(uint8_t *cache, size_t capacity, size_t *length, uint8_t *scratch,
    int (*load)(unsigned, uint8_t *, size_t, size_t *))
{
    size_t loaded = 0;
    int result;
    if (!cache || !capacity || !length || !scratch || scratch == cache || !load) {
        return IDENTITY_ERROR;
    }
    result = load(IDENTITY_TRUST, scratch, capacity, &loaded);
    if (result == IDENTITY_ABSENT) {
        *length = 0;
    } else if (result == IDENTITY_OK) {
        if (loaded > capacity) {
            return IDENTITY_ERROR;
        }
        memcpy(cache, scratch, loaded);
        *length = loaded;
    }
    return result;
}
