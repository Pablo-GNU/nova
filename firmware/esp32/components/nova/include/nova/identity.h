#ifndef NOVA_IDENTITY_H
#define NOVA_IDENTITY_H

#include <stddef.h>
#include <stdint.h>
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/wolfcrypt/random.h>

#define NOVA_FINGERPRINT_SIZE 97
#define NOVA_IDENTITY_KEY_DER_MAX 7520
#define NOVA_IDENTITY_SPKI_DER_MAX 2614
#define NOVA_IDENTITY_CSR_DER_MAX 7400

/* On ESP32 the caller must guarantee hardware entropy: enable the radio or
 * bootloader_random_enable before initializing and using the RNG. */
int nova_identity_generate(WC_RNG *rng, uint8_t *key_der, size_t cap, size_t *len);
int nova_identity_spki(const uint8_t *key_der, size_t len, uint8_t *out,
    size_t cap, size_t *out_len);
int nova_identity_fingerprint(const uint8_t *key_der, size_t len,
    char out[NOVA_FINGERPRINT_SIZE]);
int nova_identity_csr(WC_RNG *rng, const uint8_t *key_der, size_t len,
    uint8_t *out, size_t cap, size_t *out_len);

#endif
