#ifndef UI_BOUND_RECORD_H
#define UI_BOUND_RECORD_H
#include <stddef.h>
#include <stdint.h>
#define BOUND_MAX_ADDRS 16u
#define BOUND_MAX_TEXT 255u
typedef struct { const uint8_t *data; size_t length; } bound_slice;
typedef struct {
    bound_slice node;
    bound_slice addresses[BOUND_MAX_ADDRS];
    size_t count;
    bound_slice ca;
    bound_slice certificate;
} bound_record;
size_t bound_record_encode(uint8_t *out, size_t capacity, const bound_record *record);
int bound_record_decode(bound_record *out, const uint8_t *data, size_t length);
#endif
