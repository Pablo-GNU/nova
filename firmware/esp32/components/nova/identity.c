#include "nova/identity.h"

#include <string.h>
#include <wolfssl/wolfcrypt/memory.h>
#include <wolfssl/wolfcrypt/sha512.h>
#include <wolfssl/wolfcrypt/hash.h>
#include <wolfssl/wolfcrypt/wc_mldsa.h>

_Static_assert(NOVA_IDENTITY_KEY_DER_MAX >= WC_MLDSA_87_BOTH_KEY_DER_SIZE,
    "private key buffer too small");
_Static_assert(NOVA_IDENTITY_SPKI_DER_MAX >= WC_MLDSA_87_PUB_KEY_DER_SIZE,
    "SPKI buffer too small");
_Static_assert(NOVA_IDENTITY_CSR_DER_MAX >= WC_MLDSA_87_PUB_KEY_DER_SIZE +
    WC_MLDSA_87_SIG_SIZE + 100, "CSR buffer too small");

static const unsigned char algorithm[] = {
    0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13
};
static const unsigned char subject[] = {
    0x30, 0x0f, 0x31, 0x0d, 0x30, 0x0b, 0x06, 0x03, 0x55, 0x04, 0x03,
    0x0c, 0x04, 0x6e, 0x6f, 0x76, 0x61
};

static void wipe(void *ptr, size_t len)
{
    volatile unsigned char *p = ptr;
    while (len--) {
        *p++ = 0;
    }
}

static wc_MlDsaKey *key_new(void)
{
    wc_MlDsaKey *key = XMALLOC(sizeof(*key), NULL, DYNAMIC_TYPE_TMP_BUFFER);
    if (key == NULL) {
        return NULL;
    }
    memset(key, 0, sizeof(*key));
    if (wc_MlDsaKey_Init(key, NULL, INVALID_DEVID) != 0) {
        wipe(key, sizeof(*key));
        XFREE(key, NULL, DYNAMIC_TYPE_TMP_BUFFER);
        return NULL;
    }
    return key;
}

static void key_free(wc_MlDsaKey *key)
{
    if (key != NULL) {
        wc_MlDsaKey_Free(key);
        wipe(key, sizeof(*key));
        XFREE(key, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    }
}

/* Require our canonical key-pair encoding, including a consistent public key.
 * Re-encoding checks the full DER, rather than relying on decoder index semantics. */
static int key_load(wc_MlDsaKey *key, const uint8_t *der, size_t len)
{
    unsigned char *encoded;
    word32 idx = 0;
    int n;
    int ret = -1;
    if (der == NULL || len == 0 || len > NOVA_IDENTITY_KEY_DER_MAX) {
        return -1;
    }
    encoded = XMALLOC(NOVA_IDENTITY_KEY_DER_MAX, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    if (encoded == NULL) {
        return -1;
    }
    if (wc_MlDsaKey_SetParams(key, WC_ML_DSA_87) == 0 &&
        wc_MlDsaKey_PrivateKeyDecode(key, der, (word32)len, &idx) == 0 &&
        wc_MlDsaKey_CheckKey(key) == 0) {
        n = wc_MlDsaKey_KeyToDer(key, encoded, NOVA_IDENTITY_KEY_DER_MAX);
        if (n > 0 && (size_t)n == len && memcmp(encoded, der, len) == 0) {
            ret = 0;
        }
    }
    wipe(encoded, NOVA_IDENTITY_KEY_DER_MAX);
    XFREE(encoded, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    return ret;
}

int nova_identity_generate(WC_RNG *rng, uint8_t *key_der, size_t cap, size_t *len)
{
    wc_MlDsaKey *key = NULL;
    unsigned char *tmp = NULL;
    int n;
    int ret = -1;
    if (len != NULL) {
        *len = 0;
    }
    if (rng == NULL || key_der == NULL || len == NULL) {
        return -1;
    }
    key = key_new();
    tmp = XMALLOC(NOVA_IDENTITY_KEY_DER_MAX, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    if (key != NULL && tmp != NULL && wc_MlDsaKey_SetParams(key, WC_ML_DSA_87) == 0 &&
        wc_MlDsaKey_MakeKey(key, rng) == 0) {
        n = wc_MlDsaKey_KeyToDer(key, tmp, NOVA_IDENTITY_KEY_DER_MAX);
        if (n > 0 && (size_t)n <= cap) {
            memcpy(key_der, tmp, (size_t)n);
            *len = (size_t)n;
            ret = 0;
        }
    }
    if (tmp != NULL) {
        wipe(tmp, NOVA_IDENTITY_KEY_DER_MAX);
        XFREE(tmp, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    }
    key_free(key);
    return ret;
}

int nova_identity_spki(const uint8_t *key_der, size_t len, uint8_t *out,
    size_t cap, size_t *out_len)
{
    wc_MlDsaKey *key;
    unsigned char *tmp;
    int n;
    int ret = -1;
    if (out_len != NULL) {
        *out_len = 0;
    }
    if (key_der == NULL || out == NULL || out_len == NULL) {
        return -1;
    }
    key = key_new();
    tmp = XMALLOC(NOVA_IDENTITY_SPKI_DER_MAX, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    if (key != NULL && tmp != NULL && key_load(key, key_der, len) == 0) {
        n = wc_MlDsaKey_PublicKeyToDer(key, tmp, NOVA_IDENTITY_SPKI_DER_MAX, 1);
        if (n > 0 && (size_t)n <= cap) {
            memcpy(out, tmp, (size_t)n);
            *out_len = (size_t)n;
            ret = 0;
        }
    }
    if (tmp != NULL) {
        XFREE(tmp, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    }
    key_free(key);
    return ret;
}

int nova_identity_fingerprint(const uint8_t *key_der, size_t len,
    char out[NOVA_FINGERPRINT_SIZE])
{
    static const char hex[] = "0123456789abcdef";
    unsigned char digest[WC_SHA384_DIGEST_SIZE];
    unsigned char *spki;
    size_t n;
    int ret = -1;
    if (out == NULL) {
        return -1;
    }
    out[0] = '\0';
    spki = XMALLOC(NOVA_IDENTITY_SPKI_DER_MAX, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    if (spki != NULL && nova_identity_spki(key_der, len, spki,
            NOVA_IDENTITY_SPKI_DER_MAX, &n) == 0 &&
        wc_Sha384Hash(spki, (word32)n, digest) == 0) {
        for (size_t i = 0; i < sizeof(digest); i++) {
            out[2 * i] = hex[digest[i] >> 4];
            out[2 * i + 1] = hex[digest[i] & 15];
        }
        out[96] = '\0';
        ret = 0;
    }
    if (spki != NULL) {
        XFREE(spki, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    }
    return ret;
}

/* All variable-length objects here exceed 255 bytes and fit in 65535. */
static void header(unsigned char *out, unsigned char tag, size_t len)
{
    out[0] = tag;
    out[1] = 0x82;
    out[2] = (unsigned char)(len >> 8);
    out[3] = (unsigned char)len;
}

int nova_identity_csr(WC_RNG *rng, const uint8_t *key_der, size_t len,
    uint8_t *out, size_t cap, size_t *out_len)
{
    wc_MlDsaKey *key = NULL;
    unsigned char *tmp = NULL;
    size_t spki_len;
    size_t info_len;
    size_t total;
    size_t pos;
    word32 sig_len = WC_MLDSA_87_SIG_SIZE;
    int n;
    int ret = -1;
    if (out_len != NULL) {
        *out_len = 0;
    }
    if (rng == NULL || key_der == NULL || out == NULL || out_len == NULL) {
        return -1;
    }
    key = key_new();
    tmp = XMALLOC(NOVA_IDENTITY_CSR_DER_MAX, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    if (key == NULL || tmp == NULL || key_load(key, key_der, len) != 0) {
        goto done;
    }
    pos = 4 + 4;
    tmp[pos++] = 0x02;
    tmp[pos++] = 0x01;
    tmp[pos++] = 0x00;
    memcpy(tmp + pos, subject, sizeof(subject));
    pos += sizeof(subject);
    n = wc_MlDsaKey_PublicKeyToDer(key, tmp + pos, NOVA_IDENTITY_SPKI_DER_MAX, 1);
    if (n <= 0) {
        goto done;
    }
    spki_len = (size_t)n;
    pos += spki_len;
    tmp[pos++] = 0xa0;
    tmp[pos++] = 0x00;
    info_len = pos - 4;
    header(tmp + 4, 0x30, info_len - 4);
    memcpy(tmp + pos, algorithm, sizeof(algorithm));
    pos += sizeof(algorithm);
    header(tmp + pos, 0x03, WC_MLDSA_87_SIG_SIZE + 1);
    pos += 4;
    tmp[pos++] = 0;
    total = pos + WC_MLDSA_87_SIG_SIZE;
    if (total > cap || total > NOVA_IDENTITY_CSR_DER_MAX) {
        goto done;
    }
    header(tmp, 0x30, total - 4);
    if (wc_MlDsaKey_SignCtx(key, NULL, 0, tmp + pos, &sig_len, tmp + 4,
            (word32)info_len, rng) != 0 || sig_len != WC_MLDSA_87_SIG_SIZE) {
        goto done;
    }
    memcpy(out, tmp, total);
    *out_len = total;
    ret = 0;
done:
    if (tmp != NULL) {
        XFREE(tmp, NULL, DYNAMIC_TYPE_TMP_BUFFER);
    }
    key_free(key);
    return ret;
}
