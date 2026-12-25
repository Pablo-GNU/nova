#ifndef NOVA_PAIRING_H
#define NOVA_PAIRING_H

#include <stddef.h>
#include <stdint.h>
#include "nova/bundle.h"
#include "nova/identity.h"

#define NOVA_PAIR_LINE_MAX (256u * 1024u)
#define NOVA_PAIR_STEP_TIMEOUT_SECONDS 10
#define NOVA_PAIR_TOTAL_TIMEOUT_SECONDS 30

typedef enum {
    NOVA_PAIR_WAIT_CSR_REQUEST,
    NOVA_PAIR_WAIT_BUNDLE,
    NOVA_PAIR_COMMIT,
    NOVA_PAIR_BOUND,
    NOVA_PAIR_FAILED
} nova_pair_state;

typedef struct nova_pairing nova_pairing;

/* The RNG remains caller-owned and must outlive the pairing object. */
typedef struct {
    const char *name;
    const char *os;
    const char *user;
    const uint8_t *key_der;
    size_t key_der_len;
    WC_RNG *rng;
} nova_pairing_config;

nova_pairing *nova_pairing_new(const nova_pairing_config *cfg);
nova_pairing *nova_pairing_new_bound(const char *core_ca_fingerprint,
    const char *cert_fingerprint);
int nova_pairing_receive(nova_pairing *p, const uint8_t *data, size_t len, int64_t now);
/* Output remains valid until the next state-machine call. */
const uint8_t *nova_pairing_output(const nova_pairing *p, size_t *len);
void nova_pairing_sent(nova_pairing *p, size_t len);
nova_pair_state nova_pairing_state(const nova_pairing *p);
/* The result is borrowed and valid until the object is freed or fails. */
const nova_bundle *nova_pairing_result(const nova_pairing *p);
void nova_pairing_committed(nova_pairing *p, int ok);
void nova_pairing_free(nova_pairing *p);

#endif
