#ifndef NOVA_CERT_INTERNAL_H
#define NOVA_CERT_INTERNAL_H

#include <stddef.h>
#include <stdint.h>
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/wolfcrypt/asn.h>
#include <wolfssl/wolfcrypt/wc_mldsa.h>

int nova_cert_parse(DecodedCert *cert, const uint8_t *der, size_t len);
int nova_cert_load_public_key(wc_MlDsaKey *key, const DecodedCert *cert);
int nova_cert_verify_chain(const DecodedCert *cert, const DecodedCert *issuer,
    const uint8_t *der, size_t len, wc_MlDsaKey *key);
int nova_cert_date_seconds(const unsigned char *p, int n, int64_t *out);

#define NOVA_CERT_MISSING_SERVER_AUTH (-10)

typedef struct {
    const uint8_t *der;
    size_t len;
} nova_cert_anchor;

int nova_check_server_certificate(const uint8_t *cert, size_t cert_len, const uint8_t *ca,
    size_t ca_len, const char *host, int64_t now);
int nova_check_server_certificate_any(const uint8_t *cert, size_t cert_len,
    const nova_cert_anchor *anchors, size_t count, const char *host, int64_t now);

int nova_check_client_certificate(const uint8_t *der, size_t len, const uint8_t *ca,
    size_t ca_len, const char *node_id, const char *role, const char *fingerprint, int64_t now);

#endif
