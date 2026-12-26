#ifndef NOVA_TRUST_OFFER_H
#define NOVA_TRUST_OFFER_H

#include <stddef.h>
#include <stdint.h>

int nova_trust_offer_check(const uint8_t *current_ca, size_t current_len,
    const uint8_t *next_ca, size_t next_len, const uint8_t *signature, size_t signature_len,
    int64_t now);

#endif
