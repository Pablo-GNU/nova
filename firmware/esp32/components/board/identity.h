#ifndef BOARD_IDENTITY_H
#define BOARD_IDENTITY_H
#include <stddef.h>
#include <stdint.h>
#include "nova/identity.h"

int identity_load(uint8_t *key, size_t capacity, size_t *length,
                  char fingerprint[NOVA_FINGERPRINT_SIZE]);
/* Caller must keep Wi-Fi started while the RNG and this function are in use. */
int identity_create(WC_RNG *rng, uint8_t *key, size_t capacity, size_t *length,
                    char fingerprint[NOVA_FINGERPRINT_SIZE]);
#endif
