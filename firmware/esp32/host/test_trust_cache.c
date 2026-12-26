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

static int verification_failure;
static int checks;

static int verify(const uint8_t *bound, size_t bound_len, const uint8_t *record,
    size_t record_len, int64_t at, nova_trust_anchor out[3], size_t *count)
{
    (void)record; (void)record_len; (void)at;
    checks++;
    if (verification_failure) {
        return -1;
    }
    out[0] = (nova_trust_anchor){bound, bound_len};
    out[1] = (nova_trust_anchor){(const uint8_t *)"successor", 9};
    *count = 2;
    return 0;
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
    const uint8_t bound[] = "bound";
    nova_trust_anchor anchors[3], cached[2];
    size_t count = 0;
    assert(trust_cache_select(bound, 5, NULL, 0, 0, NULL, 0, anchors, &count, verify) == 0);
    assert(count == 2);
    memcpy(cached, anchors, sizeof(cached));
    verification_failure = 1;
    assert(trust_cache_select(bound, 5, NULL, 0, 0, cached, 2, anchors, &count, verify) == 1);
    assert(count == 2 && anchors[1].len == 9 && !memcmp(anchors[1].der, "successor", 9));
    assert(trust_cache_select((const uint8_t *)"other", 5, NULL, 0, 0, cached, 2,
        anchors, &count, verify) == 1);
    assert(count == 1 && !memcmp(anchors[0].der, "other", 5));
    verification_failure = 0;
    assert(trust_cache_select(bound, 5, NULL, 0, 0, cached, 2, anchors, &count, verify) == 0);
    assert(count == 2 && checks == 4);
    puts("trust cache tests passed");
    return 0;
}
