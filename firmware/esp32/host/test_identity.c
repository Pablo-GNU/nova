#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/ssl.h>
#include <wolfssl/wolfcrypt/wc_mldsa.h>
#include <wolfssl/wolfcrypt/sha512.h>
#include <wolfssl/wolfcrypt/hash.h>
#include <wolfssl/wolfcrypt/memory.h>
#include "nova/identity.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const unsigned char oid[] = {0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13};

static unsigned char *locate(unsigned char *p, size_t n, const unsigned char *s, size_t m)
{
    for (size_t i = 0; i + m <= n; i++) {
        if (memcmp(p + i, s, m) == 0) {
            return p + i;
        }
    }
    return NULL;
}

static size_t der_header(const unsigned char *p, size_t n, unsigned char tag, size_t *body)
{
    size_t i = 2;
    size_t len;
    assert(n >= 2 && p[0] == tag);
    len = p[1];
    if (len & 0x80) {
        size_t count = len & 0x7f;
        assert(count > 0 && count <= 2 && n >= 2 + count);
        len = 0;
        while (count--) {
            len = len * 256 + p[i++];
        }
    }
    assert(len <= n - i);
    *body = len;
    return i;
}

static size_t alloc_calls;
static size_t fail_at;
static size_t live_allocations;
static int did_fail;

static void *test_malloc(size_t size)
{
    void *p;
    alloc_calls++;
    if (fail_at != 0 && alloc_calls == fail_at) {
        did_fail = 1;
        return NULL;
    }
    p = malloc(size);
    if (p != NULL) {
        live_allocations++;
    }
    return p;
}

static void test_free(void *p)
{
    if (p != NULL) {
        assert(live_allocations > 0);
        live_allocations--;
        free(p);
    }
}

static void *test_realloc(void *p, size_t size)
{
    void *result;
    if (p == NULL) {
        return test_malloc(size);
    }
    if (size == 0) {
        test_free(p);
        return NULL;
    }
    alloc_calls++;
    if (fail_at != 0 && alloc_calls == fail_at) {
        did_fail = 1;
        return NULL;
    }
    result = realloc(p, size);
    return result;
}

static void allocation_failures(WC_RNG *rng, const unsigned char *key, size_t key_len)
{
    unsigned char output[NOVA_IDENTITY_KEY_DER_MAX];
    char fingerprint[NOVA_FINGERPRINT_SIZE];
    const char *names[] = {"generate", "spki", "fingerprint", "csr"};
    size_t baseline = live_allocations;

    for (int op = 0; op < 4; op++) {
        for (size_t nth = 1; ; nth++) {
            size_t len = 42;
            int ret;
            alloc_calls = 0;
            fail_at = nth;
            did_fail = 0;
            fprintf(stderr, "allocation test %s N=%zu\n", names[op], nth);
            if (op == 0) {
                ret = nova_identity_generate(rng, output, sizeof(output), &len);
            } else if (op == 1) {
                ret = nova_identity_spki(key, key_len, output, sizeof(output), &len);
            } else if (op == 2) {
                fingerprint[0] = 'x';
                ret = nova_identity_fingerprint(key, key_len, fingerprint);
            } else {
                ret = nova_identity_csr(rng, key, key_len, output, sizeof(output), &len);
            }
            fail_at = 0;
            assert(live_allocations == baseline);
            if (ret == 0) {
                assert(!did_fail);
                break;
            }
            assert(did_fail);
            if (op == 2) {
                assert(fingerprint[0] == '\0');
            } else {
                assert(len == 0);
            }
        }
    }
}

int main(void)
{
    WC_RNG rng;
    wc_MlDsaKey verify;
    WOLFSSL_CTX *ctx;
    unsigned char key[NOVA_IDENTITY_KEY_DER_MAX + 1];
    unsigned char other[NOVA_IDENTITY_KEY_DER_MAX];
    unsigned char spki[NOVA_IDENTITY_SPKI_DER_MAX + 1];
    unsigned char csr[NOVA_IDENTITY_CSR_DER_MAX + 1];
    unsigned char hash[WC_SHA384_DIGEST_SIZE];
    char fp[NOVA_FINGERPRINT_SIZE];
    char fp2[NOVA_FINGERPRINT_SIZE];
    char expected[NOVA_FINGERPRINT_SIZE];
    size_t kl, ol, sl, cl, n, body, h, ih, il, ah, al, bh, bl;
    word32 idx = 0;
    int valid = 0;

    assert(wolfSSL_SetAllocators(test_malloc, test_free, test_realloc) == 0);
    assert(wolfSSL_Init() == WOLFSSL_SUCCESS);
    assert(wc_InitRng(&rng) == 0);
    assert(nova_identity_generate(&rng, key, sizeof(key) - 1, &kl) == 0);
    assert(nova_identity_generate(&rng, other, sizeof(other), &ol) == 0);
    assert(nova_identity_fingerprint(key, kl, fp) == 0);
    assert(nova_identity_fingerprint(key, kl, fp2) == 0);
    assert(strcmp(fp, fp2) == 0);
    assert(nova_identity_fingerprint(other, ol, fp2) == 0);
    assert(strcmp(fp, fp2) != 0);
    assert(nova_identity_spki(key, kl, spki, sizeof(spki) - 1, &sl) == 0);
    assert(spki[0] == 0x30 && locate(spki, sl, oid, sizeof(oid)) != NULL);
    assert(wc_Sha384Hash(spki, (word32)sl, hash) == 0);
    for (size_t i = 0; i < sizeof(hash); i++) {
        snprintf(expected + i * 2, 3, "%02x", hash[i]);
    }
    assert(strcmp(fp, expected) == 0);
    assert(nova_identity_csr(&rng, key, kl, csr, sizeof(csr) - 1, &cl) == 0);
    h = der_header(csr, cl, 0x30, &body);
    assert(h + body == cl);
    ih = der_header(csr + h, cl - h, 0x30, &il);
    assert(locate(csr + h, ih + il, spki, sl) != NULL);
    ah = der_header(csr + h + ih + il, cl - h - ih - il, 0x30, &al);
    bh = der_header(csr + h + ih + il + ah + al, cl - h - ih - il - ah - al, 0x03, &bl);
    assert(bl == WC_MLDSA_87_SIG_SIZE + 1);
    assert(csr[h + ih + il + ah + al + bh] == 0);
    assert(wc_MlDsaKey_Init(&verify, NULL, INVALID_DEVID) == 0);
    assert(wc_MlDsaKey_PrivateKeyDecode(&verify, key, (word32)kl, &idx) == 0);
    assert(wc_MlDsaKey_VerifyCtx(&verify, csr + h + ih + il + ah + al + bh + 1,
        (word32)(bl - 1), NULL, 0, csr + h, (word32)(ih + il), &valid) == 0);
    assert(valid == 1);
    wc_MlDsaKey_Free(&verify);
    ctx = wolfSSL_CTX_new(wolfTLSv1_3_client_method());
    assert(ctx != NULL);
    assert(wolfSSL_CTX_use_PrivateKey_buffer(ctx, key, (long)kl, WOLFSSL_FILETYPE_ASN1)
        == WOLFSSL_SUCCESS);
    wolfSSL_CTX_free(ctx);

    n = 7;
    other[kl - 1] = 0x5a;
    assert(nova_identity_generate(&rng, other, kl - 1, &n) < 0 && n == 0);
    assert(other[kl - 1] == 0x5a);
    assert(nova_identity_generate(&rng, other, kl, &n) == 0 && n == kl);
    spki[sl - 1] = 0x5a;
    n = 7;
    assert(nova_identity_spki(key, kl, spki, sl - 1, &n) < 0 && n == 0);
    assert(spki[sl - 1] == 0x5a);
    assert(nova_identity_spki(key, kl, spki, sl, &n) == 0 && n == sl);
    csr[cl - 1] = 0x5a;
    n = 7;
    assert(nova_identity_csr(&rng, key, kl, csr, cl - 1, &n) < 0 && n == 0);
    assert(csr[cl - 1] == 0x5a);
    assert(nova_identity_csr(&rng, key, kl, csr, cl, &n) == 0 && n == cl);
    for (size_t i = 0; i < 64; i++) {
        n = 7;
        assert(nova_identity_spki(key, kl * i / 64, spki, sizeof(spki), &n) < 0 && n == 0);
    }
    key[kl] = 0;
    n = 7;
    assert(nova_identity_spki(key, kl + 1, spki, sizeof(spki), &n) < 0 && n == 0);
    unsigned char *oid_at = locate(key, kl, oid, sizeof(oid));
    assert(oid_at != NULL);
    oid_at[8] ^= 1;
    n = 7;
    assert(nova_identity_spki(key, kl, spki, sizeof(spki), &n) < 0 && n == 0);
    oid_at[8] ^= 1;
    key[kl / 2] ^= 0x80;
    n = 7;
    assert(nova_identity_spki(key, kl, spki, sizeof(spki), &n) < 0 && n == 0);
    key[kl / 2] ^= 0x80;
    assert(nova_identity_generate(NULL, key, sizeof(key), &n) < 0 && n == 0);
    assert(nova_identity_generate(&rng, NULL, sizeof(key), &n) < 0 && n == 0);
    assert(nova_identity_generate(&rng, key, sizeof(key), NULL) < 0);
    assert(nova_identity_spki(NULL, kl, spki, sizeof(spki), &n) < 0 && n == 0);
    assert(nova_identity_spki(key, kl, NULL, sizeof(spki), &n) < 0 && n == 0);
    assert(nova_identity_spki(key, kl, spki, sizeof(spki), NULL) < 0);
    assert(nova_identity_fingerprint(NULL, kl, fp) < 0);
    assert(nova_identity_fingerprint(key, kl, NULL) < 0);
    assert(nova_identity_csr(NULL, key, kl, csr, sizeof(csr), &n) < 0 && n == 0);
    assert(nova_identity_csr(&rng, NULL, kl, csr, sizeof(csr), &n) < 0 && n == 0);
    assert(nova_identity_csr(&rng, key, kl, NULL, sizeof(csr), &n) < 0 && n == 0);
    assert(nova_identity_csr(&rng, key, kl, csr, sizeof(csr), NULL) < 0);
    allocation_failures(&rng, key, kl);
    wc_FreeRng(&rng);
    wolfSSL_Cleanup();
    assert(live_allocations == 0);
    puts("identity tests passed");
    return 0;
}
