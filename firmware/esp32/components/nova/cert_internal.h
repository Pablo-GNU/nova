#ifndef NOVA_CERT_INTERNAL_H
#define NOVA_CERT_INTERNAL_H

#include <stddef.h>
#include <stdint.h>

int nova_check_client_certificate(const uint8_t *der, size_t len, const uint8_t *ca,
    size_t ca_len, const char *node_id, const char *role, const char *fingerprint, int64_t now);

#endif
