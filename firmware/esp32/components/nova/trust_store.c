#include "nova/trust_store.h"
#include "nova/trust_offer.h"
#include "cert_internal.h"

#include <limits.h>
#include <string.h>
#include <wolfssl/wolfcrypt/memory.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER
#define HEADER_SIZE 16u
#define CA_MAX 16384u
#define SIGNATURE_MAX 8192u

static void put32(uint8_t *p, uint32_t n)
{
    p[0] = (uint8_t)(n >> 24);
    p[1] = (uint8_t)(n >> 16);
    p[2] = (uint8_t)(n >> 8);
    p[3] = (uint8_t)n;
}

static uint32_t get32(const uint8_t *p)
{
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) |
        ((uint32_t)p[2] << 8) | p[3];
}

int nova_trust_record_build(uint8_t *out, size_t cap, size_t *written,
    const uint8_t *from, size_t from_len, const uint8_t *to, size_t to_len,
    const uint8_t *signature, size_t signature_len)
{
    size_t size;
    if (!out || !written || !from || !from_len || from_len > CA_MAX || !to || !to_len ||
        to_len > CA_MAX || !signature || !signature_len || signature_len > SIGNATURE_MAX) {
        return -1;
    }
    size = HEADER_SIZE + from_len + to_len + signature_len;
    if (size > cap || size > NOVA_TRUST_RECORD_MAX) {
        return -1;
    }
    put32(out, 1);
    put32(out + 4, (uint32_t)from_len);
    put32(out + 8, (uint32_t)to_len);
    put32(out + 12, (uint32_t)signature_len);
    memcpy(out + HEADER_SIZE, from, from_len);
    memcpy(out + HEADER_SIZE + from_len, to, to_len);
    memcpy(out + HEADER_SIZE + from_len + to_len, signature, signature_len);
    *written = size;
    return 0;
}

int nova_trust_record_parse(const uint8_t *data, size_t len, nova_trust_record *out)
{
    nova_trust_record result;
    if (!data || !out || len < HEADER_SIZE || len > NOVA_TRUST_RECORD_MAX || get32(data) != 1) {
        return -1;
    }
    result.from_len = get32(data + 4);
    result.to_len = get32(data + 8);
    result.signature_len = get32(data + 12);
    if (!result.from_len || result.from_len > CA_MAX || !result.to_len || result.to_len > CA_MAX ||
        !result.signature_len || result.signature_len > SIGNATURE_MAX ||
        HEADER_SIZE + result.from_len + result.to_len + result.signature_len != len) {
        return -1;
    }
    result.from = data + HEADER_SIZE;
    result.to = result.from + result.from_len;
    result.signature = result.to + result.to_len;
    *out = result;
    return 0;
}

static int dates(const uint8_t *der, size_t len, int64_t *before, int64_t *after)
{
    DecodedCert *cert = XMALLOC(sizeof(*cert), NULL, TEMP);
    int result = -1;
    if (!cert) {
        return -1;
    }
    if (!nova_cert_parse(cert, der, len) &&
        !nova_cert_date_seconds(cert->beforeDate, cert->beforeDateLen, before) &&
        !nova_cert_date_seconds(cert->afterDate, cert->afterDateLen, after)) {
        result = 0;
    }
    wc_FreeDecodedCert(cert);
    XFREE(cert, NULL, TEMP);
    return result;
}

int nova_trust_prepare(const uint8_t *bound, size_t bound_len, const uint8_t *record,
    size_t record_len, const uint8_t *next, size_t next_len, const uint8_t *signature,
    size_t signature_len, int64_t now, uint8_t *out, size_t cap, size_t *written)
{
    nova_trust_record existing;
    nova_trust_anchor anchors[3];
    size_t count = 0;
    size_t signer;
    if (!bound || !bound_len || !next || !next_len || !signature || !signature_len ||
        !out || !written) {
        return NOVA_TRUST_INVALID;
    }
    *written = 0;
    if (!nova_trust_record_parse(record, record_len, &existing) &&
        existing.to_len == next_len && !memcmp(existing.to, next, next_len) &&
        ((existing.from_len == bound_len && !memcmp(existing.from, bound, bound_len)) ||
         (existing.to_len == bound_len && !memcmp(existing.to, bound, bound_len)))) {
        return NOVA_TRUST_SAME;
    }
    if (nova_trust_anchors(bound, bound_len, record, record_len, now, anchors, &count)) {
        return NOVA_TRUST_INVALID;
    }
    for (signer = 0; signer < count; signer++) {
        if (!nova_trust_offer_check(anchors[signer].der, anchors[signer].len, next, next_len,
                signature, signature_len, now)) {
            break;
        }
    }
    if (signer == count) {
        return NOVA_TRUST_INVALID;
    }
    if (!nova_trust_record_parse(record, record_len, &existing)) {
        const uint8_t *other = NULL;
        size_t other_len = 0;
        int64_t before, after;
        if (existing.from_len == bound_len && !memcmp(existing.from, bound, bound_len)) {
            other = existing.to;
            other_len = existing.to_len;
        } else if (existing.to_len == bound_len && !memcmp(existing.to, bound, bound_len)) {
            other = existing.from;
            other_len = existing.from_len;
        }
        if (other && (dates(other, other_len, &before, &after) || now <= after)) {
            return NOVA_TRUST_DEFER;
        }
    }
    if (nova_trust_record_build(out, cap, written, anchors[signer].der, anchors[signer].len,
            next, next_len, signature, signature_len)) {
        return NOVA_TRUST_DEFER;
    }
    return NOVA_TRUST_REPLACE;
}

int nova_trust_anchors(const uint8_t *bound_ca, size_t bound_len, const uint8_t *record,
    size_t record_len, int64_t now, nova_trust_anchor anchors_out[3], size_t *count)
{
    nova_trust_record parsed;
    const uint8_t *added;
    size_t added_len;
    int64_t from_before, from_after, to_before, to_after, verify_at;
    int add_from;
    if (!bound_ca || !bound_len || !anchors_out || !count) {
        return -1;
    }
    anchors_out[0] = (nova_trust_anchor){bound_ca, bound_len};
    *count = 1;
    if (nova_trust_record_parse(record, record_len, &parsed)) {
        return 0;
    }
    if (parsed.from_len == bound_len && !memcmp(parsed.from, bound_ca, bound_len)) {
        add_from = 0;
        added = parsed.to;
        added_len = parsed.to_len;
    } else if (parsed.to_len == bound_len && !memcmp(parsed.to, bound_ca, bound_len)) {
        add_from = 1;
        added = parsed.from;
        added_len = parsed.from_len;
    } else {
        return 0;
    }
    if (dates(parsed.from, parsed.from_len, &from_before, &from_after) ||
        dates(parsed.to, parsed.to_len, &to_before, &to_after)) {
        return 0;
    }
    verify_at = from_before > to_before ? from_before : to_before;
    if (verify_at == INT64_MAX) {
        return 0;
    }
    verify_at++;
    if (nova_trust_offer_check(parsed.from, parsed.from_len, parsed.to, parsed.to_len,
            parsed.signature, parsed.signature_len, verify_at) ||
        (add_from && (now < from_before || now > from_after)) ||
        (!add_from && (now < to_before || now > to_after))) {
        return 0;
    }
    anchors_out[1] = (nova_trust_anchor){added, added_len};
    *count = 2;
    return 0;
}
