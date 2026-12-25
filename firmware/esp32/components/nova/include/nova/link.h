#ifndef NOVA_LINK_H
#define NOVA_LINK_H

#include <stddef.h>
#include <stdint.h>
#include "nova/session_tls.h"

/* Certificate bounds must be extracted from the verified stored certificate. */
typedef struct {
    const char *node_id;
    nova_session_config session;
    int64_t not_before;
    int64_t not_after;
} nova_link_credentials;

typedef enum {
    NOVA_LINK_STOPPED,
    NOVA_LINK_NETWORK_DOWN,
    NOVA_LINK_NO_CLOCK,
    NOVA_LINK_NO_CREDENTIALS,
    NOVA_LINK_CERT_NOT_YET_VALID,
    NOVA_LINK_CERT_EXPIRED,
    NOVA_LINK_CONNECTING,
    NOVA_LINK_CONNECTED,
    NOVA_LINK_WAITING
} nova_link_state;

typedef enum {
    NOVA_LINK_REASON_NONE,
    NOVA_LINK_REASON_NETWORK,
    NOVA_LINK_REASON_TIMEOUT,
    NOVA_LINK_REASON_UNREACHABLE,
    NOVA_LINK_REASON_IDENTITY,
    NOVA_LINK_REASON_REFUSED,
    NOVA_LINK_REASON_VERSION,
    NOVA_LINK_REASON_CORE,
    NOVA_LINK_REASON_SILENT,
    NOVA_LINK_REASON_CLOSED,
    NOVA_LINK_REASON_TLS,
    NOVA_LINK_REASON_RESOURCE
} nova_link_reason;

typedef struct {
    /* Return zero and borrow credentials until the attempt returns, or nonzero if absent. */
    int (*credentials)(void *, nova_link_credentials *);
    /* Release and wipe borrowed credentials after each successful retrieval. */
    void (*release)(void *, nova_link_credentials *);
    /* Connect a socket and fill io. The factory must respect timeout_ms. */
    int (*open)(void *, const char *host, uint32_t timeout_ms, nova_session_io *io);
    void (*close)(void *, nova_session_io *io);
    int (*clock_valid)(void *);
    int64_t (*now)(void *);
    uint64_t (*ticks_ms)(void *);
    int (*random)(void *, uint8_t *, size_t);
    void (*idle)(void *, uint32_t);
    void (*message)(void *, nova_ws_type, const uint8_t *, size_t);
    void *ctx;
} nova_link_config;

typedef struct nova_link nova_link;

/* Every function must be called from the single task that owns the link. */
nova_link *nova_link_new(const nova_link_config *cfg);
void nova_link_free(nova_link *link);
void nova_link_set_network(nova_link *link, int up);
void nova_link_stop(nova_link *link);
void nova_link_retry(nova_link *link);
/* Mark the current connection useful after a successful application reply. */
void nova_link_reply_ok(nova_link *link);
uint64_t nova_link_accepted_minor(const nova_link *link);

nova_link_state nova_link_status(const nova_link *link, nova_link_reason *reason,
    uint32_t *retry_ms, const char **core_reason);
/* Connect is bounded separately; all other waiting is bounded by max_ms. */
int nova_link_step(nova_link *link, uint32_t max_ms);
/* Sending from a message callback is rejected. */
int nova_link_send(nova_link *link, nova_ws_type type, const uint8_t *data, size_t len);

#endif
