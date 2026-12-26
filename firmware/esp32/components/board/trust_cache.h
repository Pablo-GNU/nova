#ifndef BOARD_TRUST_CACHE_H
#define BOARD_TRUST_CACHE_H

#include <stddef.h>
#include <stdint.h>
#include "nova/trust_store.h"

int trust_cache_refresh(uint8_t *cache, size_t capacity, size_t *length, uint8_t *scratch,
    int (*load)(unsigned, uint8_t *, size_t, size_t *));

typedef int (*trust_verify_fn)(const uint8_t *, size_t, const uint8_t *, size_t, int64_t,
    nova_trust_anchor [3], size_t *);
int trust_cache_select(const uint8_t *bound, size_t bound_len, const uint8_t *record,
    size_t record_len, int64_t at, const nova_trust_anchor *cached, size_t cached_count,
    nova_trust_anchor out[3], size_t *count, trust_verify_fn verify);

#endif
