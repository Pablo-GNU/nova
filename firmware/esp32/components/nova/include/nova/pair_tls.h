#ifndef NOVA_PAIR_TLS_H
#define NOVA_PAIR_TLS_H

#include "nova/pairing.h"

#define NOVA_IO_WANT (-2)
#define NOVA_IO_ERROR (-1)

enum nova_pair_serve_error {
    NOVA_PAIR_TLS_ERROR = -1,
    NOVA_PAIR_TIMEOUT = -2,
    NOVA_PAIR_PROTOCOL = -3,
    NOVA_PAIR_REJECTED = -4,
    NOVA_PAIR_STORAGE = -5,
    NOVA_PAIR_CANCELLED = -6,
    /* Identity stored but acknowledgement was not delivered; use serve_bound henceforth. */
    NOVA_PAIR_UNACKNOWLEDGED = -7,
    NOVA_PAIR_RESOURCE = -8
};

/* Callbacks return bytes transferred, zero for close, or a NOVA_IO_* error.
 * wait returns a negative value on cancellation. Both clocks are caller-owned. */
typedef struct {
    int (*recv)(void *io, uint8_t *buf, size_t len);
    int (*send)(void *io, const uint8_t *buf, size_t len);
    int64_t (*now)(void *io);
    uint64_t (*ticks_ms)(void *io);
    int (*wait)(void *io, int for_write, uint32_t max_ms);
    int (*commit)(void *io, const nova_bundle *result);
    void *io;
} nova_pair_io;

/* The caller initializes wolfSSL and retains ownership of cfg, its RNG and I/O. */
int nova_pair_serve(const nova_pairing_config *cfg, const nova_pair_io *io);
int nova_pair_serve_bound(const nova_pairing_config *cfg, const char *core_ca_fingerprint,
    const char *cert_fingerprint, const nova_pair_io *io);

#endif
