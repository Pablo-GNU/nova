#ifndef NOVA_TRUST_MESSAGE_H
#define NOVA_TRUST_MESSAGE_H

#include "nova/proto.h"
#include "nova/parse.h"
#include "nova/trust_store.h"

#define NOVA_TRUST_SCRATCH_SIZE (sizeof(nova_msg_t) + NOVA_TRUST_CA_MAX + \
    NOVA_TRUST_SIGNATURE_MAX + NOVA_TRUST_RECORD_MAX)
#include <stddef.h>
#include <stdint.h>

/* The record and bound CA are borrowed; replace returns zero on success.
 * scratch must be malloc-aligned and at least NOVA_TRUST_SCRATCH_SIZE bytes. */
int nova_trust_message(const char *json, size_t len, const uint8_t *bound, size_t bound_len,
    const uint8_t *record, size_t record_len, int storage_available, int64_t now,
    const nova_env_t *env,
    int (*replace)(void *, const uint8_t *, size_t), void *ctx, void *scratch,
    size_t scratch_len, char *reply, size_t reply_cap);

#endif
