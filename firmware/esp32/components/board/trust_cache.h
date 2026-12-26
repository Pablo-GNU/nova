#ifndef BOARD_TRUST_CACHE_H
#define BOARD_TRUST_CACHE_H

#include <stddef.h>
#include <stdint.h>

int trust_cache_refresh(uint8_t *cache, size_t capacity, size_t *length, uint8_t *scratch,
    int (*load)(unsigned, uint8_t *, size_t, size_t *));

#endif
