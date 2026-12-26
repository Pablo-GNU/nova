#ifndef NOVA_RENEWER_H
#define NOVA_RENEWER_H

#include "nova/renewal_reply.h"

#define NOVA_RENEWER_BOUND 0
#define NOVA_RENEWER_PENDING 1

#define NOVA_RENEWER_IGNORED 0
#define NOVA_RENEWER_STORED 1
#define NOVA_RENEWER_FAILED 2
#define NOVA_RENEWER_INVALID 3

typedef struct nova_renewer nova_renewer;

/* load returns 1 for a record, 0 for an empty slot and -1 for an error.
 * The returned record is borrowed until the next storage callback. save must
 * atomically replace a complete record and must copy all of its fields. The
 * caller must serialize slot mutations with complete renewer API calls. */
/* The caller keeps configuration pointers and callback contexts alive until free.
 * wall returns Unix seconds; monotonic returns elapsed seconds. */
typedef struct nova_renewer_config {
    void *storage;
    int (*load)(void *storage, int slot, const nova_bundle **record);
    int (*save)(void *storage, int slot, const nova_bundle *record);
    int (*erase)(void *storage, int slot);
    WC_RNG *rng;
    const uint8_t *key_der;
    size_t key_len;
    const char *fingerprint;
    int64_t (*wall)(void *clock);
    uint64_t (*monotonic)(void *clock);
    void *clock;
    /* Optional additional trusted CAs, borrowed until the next callback. */
    int (*anchors)(void *, const uint8_t *, size_t, int64_t,
        nova_renewal_anchor *, size_t *);
    void *anchors_ctx;
} nova_renewer_config;

typedef struct nova_renewer_credentials {
    const nova_bundle *bundle;
    int slot;
    int64_t not_after;
} nova_renewer_credentials;

/* The enrolled private key must match fingerprint. */
nova_renewer *nova_renewer_new(const nova_renewer_config *config);
void nova_renewer_free(nova_renewer *r);
void nova_renewer_force(nova_renewer *r);
/* Returns 1 with a snapshot valid until the next dial or free, 0 without
 * credentials, or -1 on allocation or storage failure. */
int nova_renewer_dial(nova_renewer *r, int64_t now, nova_renewer_credentials *creds);
int nova_renewer_accepted(nova_renewer *r);
int nova_renewer_refused(nova_renewer *r, int64_t now);
int nova_renewer_poll(nova_renewer *r, uint64_t accepted_minor, int64_t now,
    const nova_env_t *env, char *out, size_t cap);
void nova_renewer_sent(nova_renewer *r, int64_t now);
/* STORED does not request reconnection; use the pending record on the next dial. */
int nova_renewer_reply(nova_renewer *r, const char *json, size_t len, int64_t now);
void nova_renewer_disconnected(nova_renewer *r, int64_t now);

#endif
