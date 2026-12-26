#define _POSIX_C_SOURCE 200809L
#include "nova/trust_offer.h"
#include "nova/trust_store.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/ssl.h>
#include <wolfssl/wolfcrypt/error-crypt.h>
#include <wolfssl/wolfcrypt/wc_mldsa.h>

static size_t allocs, fail_at, live;
static int did_fail;
static int fail_key_init;

int __real_wc_MlDsaKey_Init(wc_MlDsaKey *key, void *heap, int dev_id);
int __wrap_wc_MlDsaKey_Init(wc_MlDsaKey *key, void *heap, int dev_id)
{
    if (fail_key_init) {
        return MEMORY_E;
    }
    return __real_wc_MlDsaKey_Init(key, heap, dev_id);
}

static void *tracked_malloc(size_t n)
{
    void *p;
    if (++allocs == fail_at) {
        did_fail = 1;
        return NULL;
    }
    p = malloc(n);
    if (p) {
        live++;
    }
    return p;
}

static void tracked_free(void *p)
{
    if (p) {
        assert(live);
        live--;
        free(p);
    }
}

static void *tracked_realloc(void *p, size_t n)
{
    if (!p) {
        return tracked_malloc(n);
    }
    if (!n) {
        tracked_free(p);
        return NULL;
    }
    if (++allocs == fail_at) {
        did_fail = 1;
        return NULL;
    }
    return realloc(p, n);
}

static unsigned digit(char c)
{
    assert((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'));
    return (unsigned)(c <= '9' ? c - '0' : c - 'a' + 10);
}

static uint8_t *read_hex(FILE *f, size_t *len)
{
    char *line = NULL;
    size_t cap = 0;
    ssize_t n = getline(&line, &cap, f);
    assert(n > 0 && line[n - 1] == '\n' && (n - 1) % 2 == 0);
    *len = (size_t)(n - 1) / 2;
    uint8_t *out = malloc(*len);
    assert(out);
    for (size_t i = 0; i < *len; i++) {
        out[i] = (uint8_t)(digit(line[2 * i]) * 16 + digit(line[2 * i + 1]));
    }
    free(line);
    return out;
}

int main(void)
{
    FILE *f = fopen("build/trust-cases.txt", "r");
    long long now;
    size_t len[21], baseline, failures = 0;
    uint8_t *v[21];
    assert(f && fscanf(f, "%lld\n", &now) == 1);
    for (size_t i = 0; i < 21; i++) {
        v[i] = read_hex(f, &len[i]);
    }
    assert(fclose(f) == 0);
    assert(wolfSSL_SetAllocators(tracked_malloc, tracked_free, tracked_realloc) == 0);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    baseline = live;
#define CHECK(a, b, s) nova_trust_offer_check(v[a], len[a], v[b], len[b], v[s], len[s], now)
    assert(CHECK(0, 1, 5) == 0);
    assert(CHECK(0, 1, 6) == NOVA_TRUST_OFFER_INVALID);
    allocs = 0;
    fail_at = 1;
    assert(CHECK(0, 1, 5) == NOVA_TRUST_OFFER_RESOURCE);
    fail_at = 0;
    assert(live == baseline);
    fail_key_init = 1;
    assert(CHECK(0, 1, 5) == NOVA_TRUST_OFFER_RESOURCE);
    fail_key_init = 0;
    assert(live == baseline);
    uint8_t *record = malloc(NOVA_TRUST_RECORD_MAX);
    size_t written = 0;
    assert(record);
    allocs = 0;
    fail_at = 1;
    assert(nova_trust_prepare(v[0], len[0], NULL, 0, v[1], len[1], v[5], len[5], now,
        record, NOVA_TRUST_RECORD_MAX, &written) == NOVA_TRUST_DEFER);
    fail_at = 0;
    assert(live == baseline && written == 0);
    assert(nova_trust_record_build(record, NOVA_TRUST_RECORD_MAX, &written, v[0], len[0],
        v[1], len[1], v[5], len[5]) == 0);
    nova_trust_anchor anchors[3];
    size_t count = 0;
    fail_key_init = 1;
    assert(nova_trust_anchors(v[0], len[0], record, written, now, anchors, &count) ==
        NOVA_TRUST_OFFER_RESOURCE);
    assert(count == 1);
    fail_key_init = 0;
    assert(live == baseline);
    free(record);
    assert(CHECK(0, 0, 7) != 0);
    assert(CHECK(0, 2, 8) != 0);
    assert(CHECK(3, 1, 9) != 0);
    assert(CHECK(0, 4, 10) != 0);
    v[1][len[1] / 2] ^= 1;
    assert(CHECK(0, 1, 5) != 0);
    v[1][len[1] / 2] ^= 1;
    v[5][len[5] / 2] ^= 1;
    assert(CHECK(0, 1, 5) != 0);
    v[5][len[5] / 2] ^= 1;
    assert(nova_trust_offer_check(v[0], len[0] - 1, v[1], len[1], v[5], len[5], now) != 0);
    assert(nova_trust_offer_check(v[0], len[0], v[1], len[1] - 1, v[5], len[5], now) != 0);
    assert(live == baseline);
    for (size_t scenario = 0; scenario < 15; scenario++) {
        for (size_t i = 1; ; i++) {
            allocs = 0;
            did_fail = 0;
            fail_at = i;
            if (scenario == 6) {
                v[1][len[1] / 2] ^= 1;
            }
            if (scenario == 7) {
                v[5][len[5] / 2] ^= 1;
            }
            int result;
            switch (scenario) {
                case 0:
                    result = CHECK(0, 1, 5);
                    break;
                case 1:
                    result = CHECK(0, 1, 6);
                    break;
                case 2:
                    result = CHECK(0, 0, 7);
                    break;
                case 3:
                    result = CHECK(0, 2, 8);
                    break;
                case 4:
                    result = CHECK(3, 1, 9);
                    break;
                case 5:
                    result = CHECK(0, 4, 10);
                    break;
                case 6:
                case 7:
                    result = CHECK(0, 1, 5);
                    break;
                case 8:
                    result = nova_trust_offer_check(v[0], len[0] - 1, v[1], len[1],
                        v[5], len[5], now);
                    break;
                case 9:
                    result = nova_trust_offer_check(v[0], len[0], v[1], len[1] - 1,
                        v[5], len[5], now);
                    break;
                case 10:
                    result = CHECK(0, 11, 12);
                    break;
                case 11:
                    result = CHECK(0, 13, 14);
                    break;
                case 12:
                    result = CHECK(0, 15, 16);
                    break;
                case 13:
                    result = CHECK(0, 17, 18);
                    break;
                default:
                    result = CHECK(19, 1, 20);
                    break;
            }
            fail_at = 0;
            if (scenario == 6) {
                v[1][len[1] / 2] ^= 1;
            }
            if (scenario == 7) {
                v[5][len[5] / 2] ^= 1;
            }
            assert(live == baseline);
            if (scenario == 0 && did_fail && result != 0) {
                if (result != NOVA_TRUST_OFFER_RESOURCE) {
                    fprintf(stderr, "allocation %zu misclassified as invalid\n", i);
                }
                assert(result == NOVA_TRUST_OFFER_RESOURCE);
            }
            if (scenario != 0 && result == 0) {
                fprintf(stderr, "invalid scenario %zu accepted at allocation %zu\n", scenario, i);
                assert(result != 0);
            }
            if (!did_fail) {
                if (scenario == 0) {
                    assert(result == 0);
                }
                break;
            }
            failures++;
        }
    }
#undef CHECK
    wolfSSL_Cleanup();
    assert(live == 0);
    for (size_t i = 0; i < 21; i++) {
        free(v[i]);
    }
    printf("trust offer tests passed: 14 invalid scenarios, %zu allocation failures\n", failures);
    return 0;
}
