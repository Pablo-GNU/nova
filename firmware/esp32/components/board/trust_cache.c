#include "trust_cache.h"
#include "identity_store.h"

#include <string.h>

int trust_cache_select(const uint8_t *bound, size_t bound_len, const uint8_t *record,
    size_t record_len, int64_t at, const nova_trust_anchor *cached, size_t cached_count,
    nova_trust_anchor out[3], size_t *count, trust_verify_fn verify)
{
    if (!verify(bound, bound_len, record, record_len, at, out, count)) {
        return 0;
    }
    out[0] = (nova_trust_anchor){bound, bound_len};
    *count = 1;
    if (cached && cached_count <= 3 && cached_count > 0 && cached[0].len == bound_len &&
        !memcmp(cached[0].der, bound, bound_len)) {
        for (size_t i = 1; i < cached_count; i++) {
            out[i] = cached[i];
        }
        *count = cached_count;
    }
    return 1;
}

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
