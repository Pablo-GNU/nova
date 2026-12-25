#ifndef NOVA_WS_H
#define NOVA_WS_H

#include <stddef.h>
#include <stdint.h>
#include "nova/identity.h"

#define NOVA_WS_HEADERS_MAX 8192u
#define NOVA_WS_MESSAGE_MAX (1024u * 1024u)
#define NOVA_WS_ERROR_PROTOCOL (-1)
#define NOVA_WS_ERROR_RESOURCE (-2)

typedef enum {
    NOVA_WS_TEXT = 1,
    NOVA_WS_BINARY = 2,
    NOVA_WS_CLOSE = 8,
    NOVA_WS_PING = 9,
    NOVA_WS_PONG = 10
} nova_ws_type;

typedef struct {
    nova_ws_type type;
    const uint8_t *data;
    size_t len;
    int skipped;
} nova_ws_message;

typedef struct nova_ws_upgrade nova_ws_upgrade;
typedef struct nova_ws_reader nova_ws_reader;

/* The caller generates a fresh 16-byte nonce with its cryptographic RNG. */
nova_ws_upgrade *nova_ws_upgrade_new(const char *host, const uint8_t nonce[16]);
const uint8_t *nova_ws_upgrade_request(const nova_ws_upgrade *u, size_t *len);
/* Returns 1 on a complete response, 0 when more bytes are needed, or -1 on error.
 * consumed excludes any post-header bytes, which go to the frame reader. */
int nova_ws_upgrade_feed(nova_ws_upgrade *u, const uint8_t *data, size_t len, size_t *consumed);
int nova_ws_upgrade_status(const nova_ws_upgrade *u);
const char *nova_ws_upgrade_reason(const nova_ws_upgrade *u);
void nova_ws_upgrade_free(nova_ws_upgrade *u);

/* Output must have room for the complete frame; every frame uses a fresh RNG mask. */
int nova_ws_frame_write(WC_RNG *rng, nova_ws_type type, const uint8_t *data, size_t len,
    uint8_t *out, size_t cap, size_t *written);
nova_ws_reader *nova_ws_reader_new(size_t keep_limit);
/* Returns 1 for an event, 0 if incomplete, or -1 on error. Event data is borrowed until
 * the next reader call. A skipped event contains the original type and total length. */
int nova_ws_reader_feed(nova_ws_reader *r, const uint8_t *data, size_t len,
    size_t *consumed, nova_ws_message *message);
void nova_ws_reader_free(nova_ws_reader *r);

#endif
