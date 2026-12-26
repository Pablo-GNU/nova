#include "trust_cache.h"
#include "identity_store.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

static int mode;
static int attempts;

static int load(unsigned type, uint8_t *out, size_t cap, size_t *len)
{
    assert(type == IDENTITY_TRUST && cap >= 3);
    attempts++;
    if (mode == 1) {
        memset(out, 0xee, cap);
        return IDENTITY_ERROR;
    }
    if (mode == 2) {
        return IDENTITY_ABSENT;
    }
    if (mode == 4) {
        return IDENTITY_CORRUPT;
    }
    if (mode == 5) {
        *len = cap + 1;
        return IDENTITY_OK;
    }
    memcpy(out, mode == 3 ? "new" : "old", 3);
    *len = 3;
    return IDENTITY_OK;
}

int main(void)
{
    uint8_t cache[16] = {0}, scratch[16];
    size_t len = 0;
    assert(trust_cache_refresh(cache, sizeof(cache), &len, scratch, load) == IDENTITY_OK);
    assert(len == 3 && !memcmp(cache, "old", 3));
    mode = 1;
    assert(trust_cache_refresh(cache, sizeof(cache), &len, scratch, load) == IDENTITY_ERROR);
    assert(len == 3 && !memcmp(cache, "old", 3));
    mode = 4;
    assert(trust_cache_refresh(cache, sizeof(cache), &len, scratch, load) == IDENTITY_CORRUPT);
    assert(len == 3 && !memcmp(cache, "old", 3));
    mode = 5;
    assert(trust_cache_refresh(cache, sizeof(cache), &len, scratch, load) == IDENTITY_ERROR);
    assert(len == 3 && !memcmp(cache, "old", 3));
    mode = 3;
    assert(trust_cache_refresh(cache, sizeof(cache), &len, scratch, load) == IDENTITY_OK);
    assert(attempts == 5 && len == 3 && !memcmp(cache, "new", 3));
    mode = 2;
    assert(trust_cache_refresh(cache, sizeof(cache), &len, scratch, load) == IDENTITY_ABSENT);
    assert(len == 0);
    puts("trust cache tests passed");
    return 0;
}
