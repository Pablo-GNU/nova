#include "cert_internal.h"
#include "nova/bundle.h"

#include <string.h>
#include <wolfssl/wolfcrypt/memory.h>
#include <wolfssl/wolfcrypt/error-crypt.h>
#include <wolfssl/wolfcrypt/oid_sum.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER

int nova_check_server_certificate_any(const uint8_t *cert, size_t cert_len,
    const nova_cert_anchor *anchors, size_t count, const char *host, int64_t now)
{
    int first;
    if (!anchors || !count) {
        return NOVA_BUNDLE_MALFORMED;
    }
    first = nova_check_server_certificate(cert, cert_len, anchors[0].der, anchors[0].len,
        host, now);
    if (first == 0) {
        return 0;
    }
    for (size_t i = 1; i < count; i++) {
        if (nova_check_server_certificate(cert, cert_len, anchors[i].der, anchors[i].len,
                host, now) == 0) {
            return 0;
        }
    }
    return first;
}

static int ipv4(const char *text, size_t len, uint8_t out[4])
{
    size_t i = 0;
    for (size_t part = 0; part < 4; part++) {
        size_t start = i;
        unsigned value = 0;
        while (i < len && text[i] >= '0' && text[i] <= '9') {
            value = value * 10 + (unsigned)(text[i++] - '0');
            if (value > 255 || i - start > 3) {
                return 0;
            }
        }
        if (i == start || (i - start > 1 && text[start] == '0')) {
            return 0;
        }
        out[part] = (uint8_t)value;
        if (part != 3 && (i >= len || text[i++] != '.')) {
            return 0;
        }
    }
    return i == len;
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

static int ipv6(const char *text, uint8_t out[16])
{
    uint16_t words[8] = {0};
    size_t count = 0;
    int compressed = -1;
    const char *p = text;
    if (*p == ':') {
        if (p[1] != ':') {
            return 0;
        }
        compressed = 0;
        p += 2;
    }
    while (*p) {
        const char *start = p;
        unsigned value = 0;
        size_t digits = 0;
        if (count >= 8) {
            return 0;
        }
        while (hex_digit(*p) >= 0) {
            value = value * 16 + (unsigned)hex_digit(*p++);
            digits++;
            if (digits > 4) {
                return 0;
            }
        }
        if (*p == '.') {
            uint8_t tail[4];
            size_t remaining = strlen(start);
            if (count > 6 || !ipv4(start, remaining, tail)) {
                return 0;
            }
            words[count++] = (uint16_t)((unsigned)tail[0] * 256 + tail[1]);
            words[count++] = (uint16_t)((unsigned)tail[2] * 256 + tail[3]);
            p = start + remaining;
            break;
        }
        if (!digits) {
            return 0;
        }
        words[count++] = (uint16_t)value;
        if (!*p) {
            break;
        }
        if (*p++ != ':') {
            return 0;
        }
        if (*p == ':') {
            if (compressed >= 0) {
                return 0;
            }
            compressed = (int)count;
            p++;
        } else if (!*p) {
            return 0;
        }
    }
    if (compressed >= 0) {
        if (count >= 8) {
            return 0;
        }
        size_t tail = count - (size_t)compressed;
        memmove(words + 8 - tail, words + compressed, tail * sizeof(words[0]));
        memset(words + compressed, 0, (8 - count) * sizeof(words[0]));
        count = 8;
    }
    if (count != 8) {
        return 0;
    }
    for (size_t i = 0; i < 8; i++) {
        out[2 * i] = (uint8_t)(words[i] >> 8);
        out[2 * i + 1] = (uint8_t)words[i];
    }
    return 1;
}

static int dns_match(const char *host, const DNS_entry *entry)
{
    size_t n = strlen(host);
    if (entry->len < 0 || (size_t)entry->len != n) {
        return 0;
    }
    for (size_t i = 0; i < n; i++) {
        unsigned char a = (unsigned char)host[i];
        unsigned char b = (unsigned char)entry->name[i];
        if (a == 0 || b == 0 || a >= 0x80 || b >= 0x80 || a == '*' || b == '*') {
            return 0;
        }
        if (a >= 'A' && a <= 'Z') {
            a += 'a' - 'A';
        }
        if (b >= 'A' && b <= 'Z') {
            b += 'a' - 'A';
        }
        if (a != b) {
            return 0;
        }
    }
    return 1;
}

static int valid_dns(const char *host, size_t len)
{
    size_t start = 0;
    int numeric = 1;
    int hexadecimal = 0;
    for (size_t i = 0; i <= len; i++) {
        unsigned char c = (unsigned char)host[i];
        if (i == len || c == '.') {
            size_t label_len = i - start;
            if (!label_len || label_len > 63 || host[start] == '-' || host[i - 1] == '-') {
                return 0;
            }
            if (i == len) {
                return !numeric && !hexadecimal;
            }
            start = i + 1;
            numeric = 1;
            hexadecimal = 0;
            continue;
        }
        if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
            (c >= '0' && c <= '9') || c == '-' || c == '_')) {
            return 0;
        }
        if (i == start + 1 && host[start] == '0' && (c == 'x' || c == 'X')) {
            hexadecimal = 1;
        } else if (hexadecimal && hex_digit((char)c) < 0) {
            hexadecimal = 0;
        }
        if (c < '0' || c > '9') {
            numeric = 0;
        }
    }
    return 0;
}

static int host_matches(const DecodedCert *cert, const char *host)
{
    uint8_t addr[16];
    size_t n = strlen(host);
    int type = 0;
    size_t len = 0;
    if (!n || n > 253) {
        return 0;
    }
    if (ipv4(host, n, addr)) {
        type = ASN_IP_TYPE;
        len = 4;
    } else if (ipv6(host, addr)) {
        type = ASN_IP_TYPE;
        len = 16;
    } else {
        if (!valid_dns(host, n)) {
            return 0;
        }
        type = ASN_DNS_TYPE;
    }
    for (const DNS_entry *p = cert->altNames; p; p = p->next) {
        if (p->type == ASN_DNS_TYPE &&
            (p->len < 0 || !p->name || memchr(p->name, 0, (size_t)p->len))) {
            return 0;
        }
    }
    for (const DNS_entry *p = cert->altNames; p; p = p->next) {
        if (!p->name) {
            return 0;
        }
        if (p->type == type && ((type == ASN_IP_TYPE && p->len >= 0 &&
                (size_t)p->len == len && !memcmp(p->name, addr, len)) ||
            (type == ASN_DNS_TYPE && dns_match(host, p)))) {
            return 1;
        }
    }
    return 0;
}

static int check_dates(const DecodedCert *cert, int64_t now)
{
    int64_t before;
    int64_t after;
    if (nova_cert_date_seconds(cert->beforeDate, cert->beforeDateLen, &before) ||
        nova_cert_date_seconds(cert->afterDate, cert->afterDateLen, &after) ||
        before < 0 || after < 0) {
        return NOVA_BUNDLE_MALFORMED;
    }
    if (now < before) {
        return NOVA_BUNDLE_NOT_YET_VALID;
    }
    if (now > after) {
        return NOVA_BUNDLE_EXPIRED;
    }
    return 0;
}

int nova_check_server_certificate(const uint8_t *der, size_t len, const uint8_t *ca,
    size_t ca_len, const char *host, int64_t now)
{
    DecodedCert *cert = NULL;
    DecodedCert *issuer = NULL;
    wc_MlDsaKey *key = NULL;
    int cert_ready = 0;
    int issuer_ready = 0;
    int key_ready = 0;
    int ret = NOVA_BUNDLE_MALFORMED;
    if (!der || !len || len > UINT32_MAX || !ca || !ca_len ||
        ca_len > UINT32_MAX || !host) {
        return ret;
    }
    cert = XMALLOC(sizeof(*cert), NULL, TEMP);
    issuer = XMALLOC(sizeof(*issuer), NULL, TEMP);
    key = XMALLOC(sizeof(*key), NULL, TEMP);
    if (!cert || !issuer || !key) {
        goto done;
    }
    int cert_result = nova_cert_parse(cert, der, len);
    cert_ready = 1;
    int issuer_result = nova_cert_parse(issuer, ca, ca_len);
    issuer_ready = 1;
    if (cert_result == ASN_UNKNOWN_OID_E && cert->keyOID && cert->keyOID != ML_DSA_LEVEL5k) {
        ret = NOVA_BUNDLE_KEY;
        goto done;
    }
    if (cert_result || issuer_result || cert->criticalExt) {
        goto done;
    }
    if (cert->keyOID != ML_DSA_LEVEL5k) {
        ret = NOVA_BUNDLE_KEY;
        goto done;
    }
    ret = NOVA_BUNDLE_CHAIN;
    /* wolfSSL can suppress an allocation failure during its self-signature probe.
     * Require that probe to have succeeded rather than accepting an unchecked anchor. */
    if (!issuer->selfSigned) {
        goto done;
    }
    memset(key, 0, sizeof(*key));
    if (wc_MlDsaKey_Init(key, NULL, INVALID_DEVID) != 0) {
        goto done;
    }
    key_ready = 1;
    if (nova_cert_verify_chain(cert, issuer, der, len, key) != 0) {
        goto done;
    }
    ret = check_dates(cert, now);
    if (ret != 0) {
        goto done;
    }
    ret = check_dates(issuer, now);
    if (ret != 0) {
        goto done;
    }
    ret = NOVA_CERT_MISSING_SERVER_AUTH;
    if (!cert->extExtKeyUsageSet || !(cert->extExtKeyUsage & EXTKEYUSE_SERVER_AUTH)) {
        goto done;
    }
    ret = NOVA_BUNDLE_IDENTITY;
    if (!host_matches(cert, host)) {
        goto done;
    }
    ret = 0;
done:
    if (key_ready) {
        wc_MlDsaKey_Free(key);
    }
    if (cert_ready) {
        wc_FreeDecodedCert(cert);
    }
    if (issuer_ready) {
        wc_FreeDecodedCert(issuer);
    }
    XFREE(cert, NULL, TEMP);
    XFREE(issuer, NULL, TEMP);
    XFREE(key, NULL, TEMP);
    return ret;
}
