#ifndef NOVA_TRUST_STORE_H
#define NOVA_TRUST_STORE_H

#include <stddef.h>
#include <stdint.h>

#define NOVA_TRUST_RECORD_MAX 26000u

typedef struct {
    const uint8_t *der;
    size_t len;
} nova_trust_anchor;

typedef struct {
    const uint8_t *from;
    size_t from_len;
    const uint8_t *to;
    size_t to_len;
    const uint8_t *signature;
    size_t signature_len;
} nova_trust_record;

/* The parsed slices and returned anchors borrow their input buffers.
 * Trusting the old CA when bound to the successor assumes NVS integrity, as does
 * the bound identity itself: an NVS writer could already replace that pin. */
int nova_trust_record_build(uint8_t *out, size_t cap, size_t *written,
    const uint8_t *from, size_t from_len, const uint8_t *to, size_t to_len,
    const uint8_t *signature, size_t signature_len);
int nova_trust_record_parse(const uint8_t *data, size_t len, nova_trust_record *out);
/* A transient verification failure returns NOVA_TRUST_OFFER_RESOURCE. */
int nova_trust_anchors(const uint8_t *bound_ca, size_t bound_len, const uint8_t *record,
    size_t record_len, int64_t now, nova_trust_anchor anchors_out[3], size_t *count);

#define NOVA_TRUST_SAME 0
#define NOVA_TRUST_REPLACE 1
#define NOVA_TRUST_INVALID (-1)
#define NOVA_TRUST_DEFER (-2)
/* REPLACE returns a complete record in caller-owned out; no storage is changed. */
int nova_trust_prepare(const uint8_t *bound, size_t bound_len, const uint8_t *record,
    size_t record_len, const uint8_t *next, size_t next_len, const uint8_t *signature,
    size_t signature_len, int64_t now, uint8_t *out, size_t cap, size_t *written);

#endif
