#include "nova/bundle.h"
#include "json_internal.h"

#include <string.h>
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/wolfcrypt/asn.h>
#include <wolfssl/wolfcrypt/memory.h>
#include <wolfssl/wolfcrypt/oid_sum.h>
#include <wolfssl/wolfcrypt/wc_mldsa.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER

void nova_bundle_free(nova_bundle *bundle)
{
    if (bundle == NULL) {
        return;
    }
    for (size_t i = 0; i < bundle->core_addrs_count; i++) {
        XFREE(bundle->core_addrs[i], NULL, TEMP);
    }
    XFREE(bundle->core_addrs, NULL, TEMP);
    XFREE(bundle->node_id, NULL, TEMP);
    XFREE(bundle->ca_cert, NULL, TEMP);
    XFREE(bundle->client_cert, NULL, TEMP);
    memset(bundle, 0, sizeof(*bundle));
}

static char *copy_string(const char *s)
{
    size_t n = strlen(s) + 1;
    char *result = XMALLOC(n, NULL, TEMP);
    if (result != NULL) {
        memcpy(result, s, n);
    }
    return result;
}

static int hex_digit(char c)
{
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'a' && c <= 'f') {
        return c - 'a' + 10;
    }
    if (c >= 'A' && c <= 'F') {
        return c - 'A' + 10;
    }
    return -1;
}

static int decode_hex(const char *s, uint8_t **out, size_t *len)
{
    size_t n = strlen(s);
    if (n % 2 != 0) {
        return -1;
    }
    *out = XMALLOC(n / 2 + 1, NULL, TEMP);
    if (*out == NULL) {
        return -1;
    }
    for (size_t i = 0; i < n; i += 2) {
        int a = hex_digit(s[i]);
        int b = hex_digit(s[i + 1]);
        if (a < 0 || b < 0) {
            return -1;
        }
        (*out)[i / 2] = (uint8_t)(a * 16 + b);
    }
    *len = n / 2;
    return 0;
}

static int signature_ok(const uint8_t *ca, size_t ca_len, const uint8_t *sig,
    size_t sig_len, const uint8_t *bundle, size_t bundle_len)
{
    static const char domain[] = "nova-pairing-bundle-v1";
    DecodedCert *cert = NULL;
    wc_MlDsaKey *key = NULL;
    uint8_t *msg = NULL;
    int initialized = 0;
    int result = 0;
    int valid = 0;
    word32 index = 0;
    if (sig_len != WC_MLDSA_87_SIG_SIZE || ca_len == 0) {
        return 0;
    }
    cert = XMALLOC(sizeof(*cert), NULL, TEMP);
    key = XMALLOC(sizeof(*key), NULL, TEMP);
    msg = XMALLOC(sizeof(domain) + bundle_len, NULL, TEMP);
    if (cert == NULL || key == NULL || msg == NULL) {
        goto done;
    }
    wc_InitDecodedCert(cert, ca, (word32)ca_len, NULL);
    initialized = 1;
    if (wc_ParseCert(cert, CERT_TYPE, NO_VERIFY, NULL) != 0 ||
        !cert->isCA || cert->keyOID != ML_DSA_LEVEL5k) {
        goto done;
    }
    memset(key, 0, sizeof(*key));
    if (wc_MlDsaKey_Init(key, NULL, INVALID_DEVID) != 0) {
        goto done;
    }
    initialized = 2;
    if (wc_MlDsaKey_SetParams(key, WC_ML_DSA_87) != 0) {
        goto done;
    }
    if (cert->pubKeySize == 2592) {
        if (wc_MlDsaKey_ImportPubRaw(key, cert->publicKey, cert->pubKeySize) != 0) {
            goto done;
        }
    } else if (wc_MlDsaKey_PublicKeyDecode(key, cert->publicKey,
            cert->pubKeySize, &index) != 0) {
        goto done;
    }
    memcpy(msg, domain, sizeof(domain));
    memcpy(msg + sizeof(domain), bundle, bundle_len);
    if (wc_MlDsaKey_VerifyCtx(key, sig, (word32)sig_len, NULL, 0, msg,
            (word32)(sizeof(domain) + bundle_len), &valid) == 0 && valid == 1) {
        result = 1;
    }
done:
    if (initialized >= 2) {
        wc_MlDsaKey_Free(key);
    }
    if (initialized >= 1) {
        wc_FreeDecodedCert(cert);
    }
    XFREE(msg, NULL, TEMP);
    XFREE(key, NULL, TEMP);
    XFREE(cert, NULL, TEMP);
    return result;
}

static int check_client_certificate(const uint8_t *der, size_t len)
{
    DecodedCert *cert;
    int ret;
    if (len == 0) {
        return -1;
    }
    cert = XMALLOC(sizeof(*cert), NULL, TEMP);
    if (cert == NULL) {
        return -1;
    }
    wc_InitDecodedCert(cert, der, (word32)len, NULL);
    /* Chain, validity, identity and key checks are added next; do not use for pairing
     * before then. */
    ret = wc_ParseCert(cert, CERT_TYPE, NO_VERIFY, NULL);
    wc_FreeDecodedCert(cert);
    XFREE(cert, NULL, TEMP);
    return ret;
}

static int address_ok(const char *s)
{
    const char *colon = strrchr(s, ':');
    size_t n = strlen(s);
    unsigned port = 0;
    if (n > NOVA_BUNDLE_MAX_ADDR_LEN || colon == NULL || colon == s || colon[1] == '\0') {
        return 0;
    }
    for (const char *p = colon + 1; *p != '\0'; p++) {
        if (*p < '0' || *p > '9' || port > 6553 ||
            (port == 6553 && *p > '5')) {
            return 0;
        }
        port = port * 10 + (unsigned)(*p - '0');
    }
    return port != 0;
}

int nova_bundle_verify(const uint8_t *bundle, size_t bundle_len,
    const uint8_t *sig, size_t sig_len, const char *nonce_hex,
    const char own_fingerprint[97], int64_t now, nova_bundle *out)
{
    static const char *const names[] = {
        "node_id", "role", "nonce", "core_addrs", "ca_cert", "client_cert"
    };
    const cJSON *fields[6];
    const cJSON *entry;
    cJSON *root = NULL;
    nova_bundle result = {0};
    int ret = NOVA_BUNDLE_MALFORMED;
    (void)now;
    if (out != NULL) {
        memset(out, 0, sizeof(*out));
    }
    if (bundle == NULL || bundle_len == 0 || bundle_len > NOVA_BUNDLE_MAX_SIZE ||
        sig == NULL || own_fingerprint == NULL || out == NULL) {
        return ret;
    }
    root = nova_json_parse_object((const char *)bundle, bundle_len);
    if (root == NULL) {
        goto done;
    }
    for (size_t i = 0; i < 6; i++) {
        fields[i] = cJSON_GetObjectItemCaseSensitive(root, names[i]);
        if (i == 3) {
            if (!cJSON_IsArray(fields[i])) {
                goto done;
            }
        } else if (!cJSON_IsString(fields[i]) || (fields[i]->type & NOVA_EMBEDDED_NUL)) {
            goto done;
        }
    }
    cJSON_ArrayForEach(entry, fields[3]) {
        if (!cJSON_IsString(entry) || (entry->type & NOVA_EMBEDDED_NUL)) {
            goto done;
        }
    }
    if (decode_hex(fields[4]->valuestring, &result.ca_cert, &result.ca_cert_len) != 0) {
        goto done;
    }
    ret = NOVA_BUNDLE_SIGNATURE;
    if (!signature_ok(result.ca_cert, result.ca_cert_len, sig, sig_len, bundle, bundle_len)) {
        goto done;
    }
    ret = NOVA_BUNDLE_NONCE;
    if (nonce_hex != NULL && strcmp(nonce_hex, fields[2]->valuestring) != 0) {
        goto done;
    }
    ret = NOVA_BUNDLE_ADDRESS;
    result.core_addrs_count = (size_t)cJSON_GetArraySize(fields[3]);
    if (result.core_addrs_count == 0 || result.core_addrs_count > NOVA_BUNDLE_MAX_ADDRS) {
        result.core_addrs_count = 0;
        goto done;
    }
    result.core_addrs = XMALLOC(result.core_addrs_count * sizeof(char *), NULL, TEMP);
    if (result.core_addrs == NULL) {
        result.core_addrs_count = 0;
        goto done;
    }
    memset(result.core_addrs, 0, result.core_addrs_count * sizeof(char *));
    size_t i = 0;
    cJSON_ArrayForEach(entry, fields[3]) {
        if (!address_ok(entry->valuestring)) {
            goto done;
        }
        result.core_addrs[i] = copy_string(entry->valuestring);
        if (result.core_addrs[i++] == NULL) {
            goto done;
        }
    }
    ret = NOVA_BUNDLE_MALFORMED;
    if (decode_hex(fields[5]->valuestring, &result.client_cert, &result.client_cert_len) != 0) {
        goto done;
    }
    ret = NOVA_BUNDLE_CHAIN;
    if (check_client_certificate(result.client_cert, result.client_cert_len) != 0) {
        goto done;
    }
    result.node_id = copy_string(fields[0]->valuestring);
    if (result.node_id == NULL) {
        goto done;
    }
    *out = result;
    memset(&result, 0, sizeof(result));
    ret = 0;
done:
    cJSON_Delete(root);
    nova_bundle_free(&result);
    return ret;
}
