#include "nova/bundle.h"
#include "json_internal.h"
#include "cert_internal.h"

#include <string.h>
#ifndef WOLFSSL_USER_SETTINGS
#include <wolfssl/options.h>
#endif
#include <wolfssl/wolfcrypt/asn.h>
#include <wolfssl/wolfcrypt/memory.h>
#include <wolfssl/wolfcrypt/oid_sum.h>
#include <wolfssl/wolfcrypt/sha512.h>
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

int nova_cert_parse(DecodedCert *cert, const uint8_t *der, size_t len)
{
    wc_InitDecodedCert(cert, der, (word32)len, NULL);
    return wc_ParseCert(cert, CERT_TYPE, NO_VERIFY, NULL);
}

int nova_cert_load_public_key(wc_MlDsaKey *key, const DecodedCert *cert)
{
    word32 index = 0;
    if (cert->keyOID != ML_DSA_LEVEL5k || wc_MlDsaKey_SetParams(key, WC_ML_DSA_87)) {
        return -1;
    }
    if (cert->pubKeySize == 2592) {
        return wc_MlDsaKey_ImportPubRaw(key, cert->publicKey, cert->pubKeySize);
    }
    return wc_MlDsaKey_PublicKeyDecode(key, cert->publicKey, cert->pubKeySize, &index);
}

int nova_cert_verify_chain(const DecodedCert *cert, const DecodedCert *issuer,
    const uint8_t *der, size_t len, wc_MlDsaKey *key)
{
    int valid = 0;
    if (!issuer->isCA || cert->isCA || cert->signatureOID != CTC_ML_DSA_87 ||
        cert->keyOID != ML_DSA_LEVEL5k ||
        memcmp(cert->issuerHash, issuer->subjectHash, sizeof(cert->issuerHash)) ||
        cert->sigIndex <= cert->certBegin || cert->sigIndex > len ||
        cert->sigLength != WC_MLDSA_87_SIG_SIZE ||
        nova_cert_load_public_key(key, issuer) != 0 ||
        wc_MlDsaKey_VerifyCtx(key, cert->signature, cert->sigLength, NULL, 0,
            der + cert->certBegin, cert->sigIndex - cert->certBegin, &valid) != 0 || valid != 1) {
        return -1;
    }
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
    if (nova_cert_load_public_key(key, cert) != 0) {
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

static int date_digits(const unsigned char *p, int n)
{
    int value = 0;
    for (int i = 0; i < n; i++) {
        if (p[i] < '0' || p[i] > '9') {
            return -1;
        }
        value = value * 10 + p[i] - '0';
    }
    return value;
}

int nova_cert_date_seconds(const unsigned char *p, int n, int64_t *out)
{
    static const int days[] = {31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31};
    int year;
    int month;
    int day;
    int hour;
    int minute;
    int second;
    int era;
    int yoe;
    int doy;
    int doe;
    int leap;
    int year_digits;
    if (p == NULL || (n != 15 && n != 17) || p[1] != n - 2 || p[n - 1] != 'Z') {
        return -1;
    }
    year_digits = p[0] == 0x17 && n == 15 ? 2 : p[0] == 0x18 && n == 17 ? 4 : 0;
    if (year_digits == 0) {
        return -1;
    }
    p += 2;
    year = date_digits(p, year_digits);
    if (year < 0) {
        return -1;
    }
    if (year_digits == 2) {
        year += year >= 50 ? 1900 : 2000;
    }
    p += year_digits;
    month = date_digits(p, 2);
    day = date_digits(p + 2, 2);
    hour = date_digits(p + 4, 2);
    minute = date_digits(p + 6, 2);
    second = date_digits(p + 8, 2);
    leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    if (month < 1 || month > 12 || day < 1 ||
        day > days[month - 1] + (month == 2 && leap) || hour < 0 || hour > 23 ||
        minute < 0 || minute > 59 || second < 0 || second > 59) {
        return -1;
    }
    year -= month <= 2;
    era = year / 400;
    yoe = year - era * 400;
    doy = (153 * (month + (month > 2 ? -3 : 9)) + 2) / 5 + day - 1;
    doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    *out = ((int64_t)era * 146097 + doe - 719468) * 86400 +
        hour * 3600 + minute * 60 + second;
    return 0;
}

static int identity_matches(const DecodedCert *cert, const char *node, const char *role)
{
    static const char id_prefix[] = "urn:nova:id:";
    static const char role_prefix[] = "urn:nova:role:";
    size_t n = strlen(node);
    int ids = 0;
    int roles = 0;
    if (n == 0 || n > 128 || strcmp(role, "control") != 0) {
        return 0;
    }
    for (size_t i = 0; i < n; i++) {
        char c = node[i];
        if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '-')) {
            return 0;
        }
    }
    for (const DNS_entry *entry = cert->altNames; entry != NULL; entry = entry->next) {
        if (entry->type != ASN_URI_TYPE || entry->len < 0) {
            continue;
        }
        if ((size_t)entry->len >= sizeof(id_prefix) - 1 &&
            memcmp(entry->name, id_prefix, sizeof(id_prefix) - 1) == 0) {
            ids++;
            if ((size_t)entry->len != sizeof(id_prefix) - 1 + n ||
                memcmp(entry->name + sizeof(id_prefix) - 1, node, n) != 0) {
                return 0;
            }
        }
        if ((size_t)entry->len >= sizeof(role_prefix) - 1 &&
            memcmp(entry->name, role_prefix, sizeof(role_prefix) - 1) == 0) {
            roles++;
            if ((size_t)entry->len != sizeof(role_prefix) - 1 + 7 ||
                memcmp(entry->name + sizeof(role_prefix) - 1, "control", 7) != 0) {
                return 0;
            }
        }
    }
    return ids == 1 && roles == 1;
}

int nova_check_client_certificate(const uint8_t *der, size_t len, const uint8_t *ca,
    size_t ca_len, const char *node_id, const char *role, const char *fingerprint, int64_t now)
{
    static const char hex[] = "0123456789abcdef";
    DecodedCert *cert = NULL;
    DecodedCert *issuer = NULL;
    wc_MlDsaKey *key = NULL;
    unsigned char *spki = NULL;
    unsigned char digest[48];
    char computed[97];
    int64_t before;
    int64_t after;
    int initialized = 0;
    int n;
    int ret = NOVA_BUNDLE_CHAIN;
    if (!der || !len || len > NOVA_BUNDLE_MAX_SIZE || !ca || !ca_len ||
        ca_len > NOVA_BUNDLE_MAX_SIZE || !node_id || !role || !fingerprint) {
        return ret;
    }
    cert = XMALLOC(sizeof(*cert), NULL, TEMP);
    issuer = XMALLOC(sizeof(*issuer), NULL, TEMP);
    key = XMALLOC(sizeof(*key), NULL, TEMP);
    spki = XMALLOC(2614, NULL, TEMP);
    if (!cert || !issuer || !key || !spki) {
        goto done;
    }
    int cert_result = nova_cert_parse(cert, der, len);
    int issuer_result = nova_cert_parse(issuer, ca, ca_len);
    initialized = 1;
    if (cert_result != 0 || cert->criticalExt || issuer_result != 0 ||
        !cert->extExtKeyUsageSet || !(cert->extExtKeyUsage & EXTKEYUSE_CLIENT_AUTH)) {
        goto done;
    }
    memset(key, 0, sizeof(*key));
    if (wc_MlDsaKey_Init(key, NULL, INVALID_DEVID) != 0) {
        goto done;
    }
    initialized = 2;
    if (nova_cert_verify_chain(cert, issuer, der, len, key) != 0) {
        goto done;
    }
    if (nova_cert_date_seconds(cert->beforeDate, cert->beforeDateLen, &before) ||
        nova_cert_date_seconds(cert->afterDate, cert->afterDateLen, &after)) {
        goto done;
    }
    ret = NOVA_BUNDLE_NOT_YET_VALID;
    if (now < before) {
        goto done;
    }
    ret = NOVA_BUNDLE_EXPIRED;
    if (now > after) {
        goto done;
    }
    ret = NOVA_BUNDLE_IDENTITY;
    if (!identity_matches(cert, node_id, role)) {
        goto done;
    }
    ret = NOVA_BUNDLE_KEY;
    wc_MlDsaKey_Free(key);
    initialized = 1;
    memset(key, 0, sizeof(*key));
    if (wc_MlDsaKey_Init(key, NULL, INVALID_DEVID) != 0) {
        goto done;
    }
    initialized = 2;
    if (nova_cert_load_public_key(key, cert) != 0) {
        goto done;
    }
    n = wc_MlDsaKey_PublicKeyToDer(key, spki, 2614, 1);
    if (n <= 0 || wc_Sha384Hash(spki, (word32)n, digest) != 0) {
        goto done;
    }
    for (size_t i = 0; i < sizeof(digest); i++) {
        computed[2 * i] = hex[digest[i] >> 4];
        computed[2 * i + 1] = hex[digest[i] & 15];
    }
    computed[96] = '\0';
    if (strcmp(computed, fingerprint) != 0) {
        goto done;
    }
    ret = 0;
done:
    if (initialized >= 2) {
        wc_MlDsaKey_Free(key);
    }
    if (initialized >= 1) {
        wc_FreeDecodedCert(cert);
        wc_FreeDecodedCert(issuer);
    }
    XFREE(cert, NULL, TEMP);
    XFREE(issuer, NULL, TEMP);
    XFREE(key, NULL, TEMP);
    XFREE(spki, NULL, TEMP);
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
    ret = nova_check_client_certificate(result.client_cert, result.client_cert_len,
        result.ca_cert, result.ca_cert_len, fields[0]->valuestring, fields[1]->valuestring,
        own_fingerprint, now);
    if (ret != 0) {
        goto done;
    }
    ret = NOVA_BUNDLE_MALFORMED;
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
