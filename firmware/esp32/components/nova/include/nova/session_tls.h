#ifndef NOVA_SESSION_TLS_H
#define NOVA_SESSION_TLS_H

#include <stddef.h>
#include <stdint.h>

/* The transport uses the same WANT and ERROR values as nova_pair_io. */
#define NOVA_SESSION_IO_WANT (-2)
#define NOVA_SESSION_IO_ERROR (-1)

typedef enum {
    NOVA_SESSION_TRANSPORT = -1,
    NOVA_SESSION_TLS = -2,
    NOVA_SESSION_IDENTITY = -3,
    NOVA_SESSION_NOT_YET_VALID = -4,
    NOVA_SESSION_EXPIRED = -5,
    NOVA_SESSION_TIMEOUT = -6,
    NOVA_SESSION_CANCELLED = -7,
    NOVA_SESSION_RESOURCE = -8
} nova_session_error;

typedef struct {
    const char *host;
    const uint8_t *ca_der;
    size_t ca_len;
    const uint8_t *cert_der;
    size_t cert_len;
    const uint8_t *key_der;
    size_t key_len;
    uint32_t step_timeout_ms;
    uint32_t total_timeout_ms;
} nova_session_config;

typedef struct {
    int (*recv)(void *, uint8_t *, size_t);
    int (*send)(void *, const uint8_t *, size_t);
    int64_t (*now)(void *);
    uint64_t (*ticks_ms)(void *);
    int (*wait)(void *, int, uint32_t);
    void *io;
} nova_session_io;

typedef struct nova_session nova_session;

/* All wolfSSL operations belong to one task: the board is SINGLE_THREADED.
 * The caller initializes wolfSSL and keeps the transport alive until free.
 * Configuration buffers are borrowed during open; the caller owns its key copy. */
nova_session *nova_session_open(const nova_session_config *cfg, const nova_session_io *io,
    int *error);
void nova_session_free(nova_session *session);

#endif
