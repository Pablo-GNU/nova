#ifndef NOVA_RENEWAL_REPLY_H
#define NOVA_RENEWAL_REPLY_H

#include "nova/bundle.h"
#include "nova/identity.h"
#include "nova/proto.h"

#define NOVA_RENEWAL_NONCE_CAP 65u
#define NOVA_RENEWAL_CSR_CAP NOVA_IDENTITY_CSR_DER_MAX
#define NOVA_RENEWAL_REPLY_MAX (1024u * 1024u)

#define NOVA_RENEWAL_OK 0
#define NOVA_RENEWAL_IGNORED 1
#define NOVA_RENEWAL_REFUSED 2
#define NOVA_RENEWAL_REFUSED_UNAVAILABLE 3
#define NOVA_RENEWAL_PIN_MISMATCH (-10)

typedef struct {
    const uint8_t *der;
    size_t len;
} nova_renewal_anchor;

#define NOVA_RENEWAL_MAX_ANCHORS 3u

typedef struct nova_renewal_pin {
    const uint8_t *ca_cert;
    size_t ca_cert_len;
    const char *node_id;
    const char *fingerprint;
    int64_t not_after;
    const nova_renewal_anchor *anchors;
    size_t anchor_count;
} nova_renewal_pin;

typedef struct nova_renewal_result {
    nova_bundle bundle;
    uint8_t *signed_bytes;
    size_t signed_len;
    uint8_t *signature;
    size_t signature_len;
    int64_t not_after;
    size_t anchor_index;
} nova_renewal_result;

/* Negative results are NOVA_BUNDLE_* errors or NOVA_RENEWAL_PIN_MISMATCH.
 * Only NOVA_RENEWAL_OK gives the result owned fields. Free it before reuse. */
int nova_renewal_nonce(WC_RNG *rng, char *out, size_t cap);
int nova_renewal_request(WC_RNG *rng, const nova_env_t *e, const uint8_t *key_der,
    size_t key_len, const char *nonce, char *out, size_t cap);
int nova_renewal_parse(const char *json, size_t len, const char *request_id,
    const nova_renewal_pin *pin, const char *nonce, int64_t now, nova_renewal_result *out);
void nova_renewal_result_free(nova_renewal_result *result);

#endif
