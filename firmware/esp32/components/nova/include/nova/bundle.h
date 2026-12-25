#ifndef NOVA_BUNDLE_H
#define NOVA_BUNDLE_H

#include <stddef.h>
#include <stdint.h>

#define NOVA_BUNDLE_MAX_SIZE (128u * 1024u)
#define NOVA_BUNDLE_MAX_ADDRS 16u
#define NOVA_BUNDLE_MAX_ADDR_LEN 255u

enum nova_bundle_error {
    NOVA_BUNDLE_MALFORMED = -1,
    NOVA_BUNDLE_SIGNATURE = -2,
    NOVA_BUNDLE_NONCE = -3,
    NOVA_BUNDLE_ADDRESS = -4,
    NOVA_BUNDLE_CHAIN = -5,
    NOVA_BUNDLE_EXPIRED = -6,
    NOVA_BUNDLE_NOT_YET_VALID = -7,
    NOVA_BUNDLE_IDENTITY = -8,
    NOVA_BUNDLE_KEY = -9
};

typedef struct nova_bundle {
    char *node_id;
    char **core_addrs;
    size_t core_addrs_count;
    uint8_t *ca_cert;
    size_t ca_cert_len;
    uint8_t *client_cert;
    size_t client_cert_len;
} nova_bundle;

/* Incomplete: client chain, time, identity and key checks are not yet implemented.
 * Do not use for pairing. A successful result owns its fields; free before reuse. */
int nova_bundle_verify(const uint8_t *bundle, size_t bundle_len,
    const uint8_t *sig, size_t sig_len, const char *nonce_hex,
    const char own_fingerprint[97], int64_t now, nova_bundle *out);
void nova_bundle_free(nova_bundle *bundle);

#endif
