#ifndef NOVA_SESSION_TLS_H
#define NOVA_SESSION_TLS_H

#include <stddef.h>
#include <stdint.h>
#include "nova/ws.h"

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
    NOVA_SESSION_RESOURCE = -8,
    NOVA_SESSION_HTTP = -9,
    NOVA_SESSION_PROTOCOL = -10,
    NOVA_SESSION_CLOSED = -11
} nova_session_error;

/* Optional output for a refused HTTP upgrade, populated before open returns NULL. */
typedef struct {
    int status;
    char reason[128];
} nova_session_http_error;

typedef struct {
    const uint8_t *der;
    size_t len;
} nova_session_anchor;

#define NOVA_SESSION_MAX_ANCHORS 3u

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
    size_t keep_limit;
    nova_session_http_error *http_error;
    const nova_session_anchor *anchors;
    size_t anchor_count;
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
 * Configuration buffers and anchors are borrowed during open; the caller owns them. */
nova_session *nova_session_open(const nova_session_config *cfg, const nova_session_io *io,
    int *error);
/* Send a complete text or binary message. Fatal errors persist across calls. */
int nova_session_send(nova_session *session, nova_ws_type type, const uint8_t *data, size_t len);
/* Start a copied frame; advance it without exceeding max_ms on each step.
 * Do not call another send, poll or close until it completes. */
int nova_session_send_start(nova_session *session, nova_ws_type type,
    const uint8_t *data, size_t len);
/* Returns 1 when complete, 0 when pending, or a negative sticky error. */
int nova_session_send_step(nova_session *session, uint32_t max_ms);
/* Returns 1 for a message, 0 on timeout, or a negative error. A zero timeout never waits.
 * Message data is borrowed until the next poll; oversized messages have skipped set. */
int nova_session_poll(nova_session *session, uint32_t max_ms, nova_ws_message *message);
/* Counts complete incoming messages and control frames, including ignored pings. */
uint64_t nova_session_activity(const nova_session *session);
/* Send WebSocket close and TLS close_notify within one step timeout. */
int nova_session_close(nova_session *session);
void nova_session_free(nova_session *session);

#endif
