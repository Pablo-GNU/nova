#include "nova/trust_offer.h"
#include "cert_internal.h"

#include <string.h>
#include <wolfssl/wolfcrypt/memory.h>
#include <wolfssl/wolfcrypt/error-crypt.h>
#include <wolfssl/wolfcrypt/oid_sum.h>
#include <wolfssl/wolfcrypt/sha512.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER
#define CA_MAX 16384

int nova_trust_offer_check(const uint8_t *current_ca, size_t current_len,
    const uint8_t *next_ca, size_t next_len, const uint8_t *signature, size_t signature_len,
    int64_t now)
{
    static const uint8_t purpose[] = "nova trust offer v1";
    DecodedCert *current = NULL;
    DecodedCert *next = NULL;
    wc_MlDsaKey *key = NULL;
    uint8_t *message = NULL;
    int current_ready = 0;
    int next_ready = 0;
    int key_ready = 0;
    int valid = 0;
    int ret = NOVA_TRUST_OFFER_INVALID;
    int64_t current_after, next_before, next_after;
    size_t message_len = sizeof(purpose) - 1 + WC_SHA384_DIGEST_SIZE + next_len;
    if (!current_ca || !current_len || current_len > CA_MAX || !next_ca || !next_len ||
        next_len > CA_MAX || !signature || signature_len != WC_MLDSA_87_SIG_SIZE ||
        (current_len == next_len && memcmp(current_ca, next_ca, current_len) == 0)) {
        return -1;
    }
    current = XMALLOC(sizeof(*current), NULL, TEMP);
    next = XMALLOC(sizeof(*next), NULL, TEMP);
    key = XMALLOC(sizeof(*key), NULL, TEMP);
    message = XMALLOC(message_len, NULL, TEMP);
    if (!current || !next || !key || !message) {
        ret = NOVA_TRUST_OFFER_RESOURCE;
        goto done;
    }
    wc_InitDecodedCert(current, current_ca, (word32)current_len, NULL);
    current_ready = 1;
    int current_result = wc_ParseCert(current, CA_TYPE, NO_VERIFY, NULL);
    int next_result = nova_cert_parse(next, next_ca, next_len);
    next_ready = 1;
    if (current_result == MEMORY_E || next_result == MEMORY_E) {
        ret = NOVA_TRUST_OFFER_RESOURCE;
        goto done;
    }
    if (current_result || next_result || current->keyOID != ML_DSA_LEVEL5k ||
        next->keyOID != ML_DSA_LEVEL5k || next->signatureOID != CTC_ML_DSA_87 ||
        !next->selfIssued || !next->isCA || !next->pathLengthSet || next->pathLength != 0 ||
        next->sigIndex <= next->certBegin || next->sigIndex > next_len ||
        next->sigLength != WC_MLDSA_87_SIG_SIZE ||
        (next->extKeyUsageSet && !(next->extKeyUsage & KEYUSE_KEY_CERT_SIGN)) ||
        nova_cert_date_seconds(current->afterDate, current->afterDateLen, &current_after) ||
        nova_cert_date_seconds(next->beforeDate, next->beforeDateLen, &next_before) ||
        nova_cert_date_seconds(next->afterDate, next->afterDateLen, &next_after) ||
        now > current_after || now < next_before || now > next_after ||
        next_after <= current_after) {
        goto done;
    }
    memset(key, 0, sizeof(*key));
    if (wc_MlDsaKey_Init(key, NULL, INVALID_DEVID) != 0) {
        ret = NOVA_TRUST_OFFER_RESOURCE;
        goto done;
    }
    key_ready = 1;
    int key_result = nova_cert_load_public_key(key, next);
    if (key_result != 0) {
        if (key_result == MEMORY_E || key_result == -1) {
            ret = NOVA_TRUST_OFFER_RESOURCE;
        }
        goto done;
    }
    int next_valid = 0;
    int next_verify = wc_MlDsaKey_VerifyCtx(key, next->signature, next->sigLength, NULL, 0,
        next_ca + next->certBegin, next->sigIndex - next->certBegin, &next_valid);
    if (next_verify != 0) {
        ret = next_verify == SIG_VERIFY_E ? NOVA_TRUST_OFFER_INVALID :
            NOVA_TRUST_OFFER_RESOURCE;
        goto done;
    }
    if (next_valid != 1) {
        goto done;
    }
    wc_MlDsaKey_Free(key);
    key_ready = 0;
    memset(key, 0, sizeof(*key));
    if (wc_MlDsaKey_Init(key, NULL, INVALID_DEVID) != 0) {
        ret = NOVA_TRUST_OFFER_RESOURCE;
        goto done;
    }
    key_ready = 1;
    key_result = nova_cert_load_public_key(key, current);
    if (key_result != 0) {
        if (key_result == MEMORY_E || key_result == -1) {
            ret = NOVA_TRUST_OFFER_RESOURCE;
        }
        goto done;
    }
    memcpy(message, purpose, sizeof(purpose) - 1);
    if (wc_Sha384Hash(current_ca, (word32)current_len, message + sizeof(purpose) - 1)) {
        ret = NOVA_TRUST_OFFER_RESOURCE;
        goto done;
    }
    memcpy(message + sizeof(purpose) - 1 + WC_SHA384_DIGEST_SIZE, next_ca, next_len);
    int verify_result = wc_MlDsaKey_VerifyCtx(key, signature, (word32)signature_len, NULL, 0,
        message, (word32)message_len, &valid);
    if (verify_result != 0) {
        ret = verify_result == SIG_VERIFY_E ? NOVA_TRUST_OFFER_INVALID :
            NOVA_TRUST_OFFER_RESOURCE;
    } else if (valid == 1) {
        ret = 0;
    }
done:
    if (key_ready) {
        wc_MlDsaKey_Free(key);
    }
    if (current_ready) {
        wc_FreeDecodedCert(current);
    }
    if (next_ready) {
        wc_FreeDecodedCert(next);
    }
    XFREE(message, NULL, TEMP);
    XFREE(key, NULL, TEMP);
    XFREE(next, NULL, TEMP);
    XFREE(current, NULL, TEMP);
    return ret;
}
