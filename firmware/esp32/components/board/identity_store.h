#ifndef BOARD_IDENTITY_STORE_H
#define BOARD_IDENTITY_STORE_H
#include <stddef.h>
#include <stdint.h>
enum {
    IDENTITY_OK = 0,
    IDENTITY_ABSENT = 1,
    IDENTITY_ERROR = -1,
    IDENTITY_EXISTS = -2,
    IDENTITY_CORRUPT = -3,
    IDENTITY_PARTITION_ABSENT = -4
};
#define IDENTITY_PENDING 256u
#define IDENTITY_RENEW_LIMIT 18000u
#define IDENTITY_TRUST 257u
#define IDENTITY_TRUST_LIMIT 26000u
/* Call once at boot, after default NVS initialization and before starting tasks. */
void identity_store_init(void);
int identity_store_load(unsigned type, uint8_t *out, size_t capacity, size_t *length);
int identity_store_create(unsigned type, const uint8_t *payload, size_t length);
int identity_store_replace(unsigned type, const uint8_t *payload, size_t length);
int identity_store_erase(unsigned type);
/* 0 absent, 1 present (including malformed entries), -1 read error. */
int identity_store_present(unsigned type);
#endif
