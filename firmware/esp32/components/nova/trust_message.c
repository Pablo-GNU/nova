#include "nova/trust_message.h"

#include <string.h>
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/wolfcrypt/sha512.h>
#include <wolfssl/wolfcrypt/hash.h>

int nova_trust_message(const char *json, size_t len, const uint8_t *bound, size_t bound_len,
    const uint8_t *record, size_t record_len, int storage_available, int64_t now,
    const nova_env_t *env,
    int (*replace)(void *, const uint8_t *, size_t), void *ctx, void *scratch,
    size_t scratch_len, char *reply, size_t reply_cap)
{
    static const char digits[] = "0123456789abcdef";
    nova_msg_t *parsed = scratch;
    uint8_t *next;
    uint8_t *signature;
    uint8_t *encoded;
    uint8_t digest[WC_SHA384_DIGEST_SIZE];
    char fingerprint[97];
    size_t next_len, signature_len, encoded_len = 0;
    int decision;
    const char *reason = NULL;
    nova_env_t response;
    if (!scratch || scratch_len < NOVA_TRUST_SCRATCH_SIZE || !env || !replace ||
        !bound || !bound_len || !reply || nova_parse(json, len, parsed) ||
        parsed->kind != NOVA_MSG_TRUST_UPDATE) {
        return -1;
    }
    next = (uint8_t *)(parsed + 1);
    signature = next + NOVA_TRUST_CA_MAX;
    encoded = signature + NOVA_TRUST_SIGNATURE_MAX;
    if (nova_parse_trust_update(json, len, next, NOVA_TRUST_CA_MAX, &next_len, signature,
            NOVA_TRUST_SIGNATURE_MAX, &signature_len) ||
        wc_Sha384Hash(next, (word32)next_len, digest)) {
        return -1;
    }
    for (size_t i = 0; i < sizeof(digest); i++) {
        fingerprint[2 * i] = digits[digest[i] >> 4];
        fingerprint[2 * i + 1] = digits[digest[i] & 15];
    }
    fingerprint[96] = 0;
    response = *env;
    response.ref = parsed->id;
    if (nova_build_trust_update_result(reply, reply_cap, &response, fingerprint, false,
            "storage") < 0) {
        return -1;
    }
    decision = storage_available ?
        nova_trust_prepare(bound, bound_len, record, record_len, next, next_len,
            signature, signature_len, now, encoded, NOVA_TRUST_RECORD_MAX, &encoded_len) :
        NOVA_TRUST_DEFER;
    if (decision == NOVA_TRUST_INVALID) {
        reason = "invalid";
    } else if (decision == NOVA_TRUST_DEFER ||
        (decision == NOVA_TRUST_REPLACE && replace(ctx, encoded, encoded_len))) {
        reason = "storage";
    }
    return nova_build_trust_update_result(reply, reply_cap, &response, fingerprint,
        reason == NULL, reason);
}
