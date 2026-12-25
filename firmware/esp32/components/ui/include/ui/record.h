#ifndef UI_RECORD_H
#define UI_RECORD_H
#include <stddef.h>
#include <stdint.h>
#define RECORD_HEADER_SIZE 16u
#define RECORD_KEY 1u
#define RECORD_BOUND 2u
size_t record_encode(uint8_t *out, size_t capacity, unsigned type,
                     const uint8_t *payload, size_t length);
int record_decode(const uint8_t *data, size_t length, unsigned type,
                  const uint8_t **payload, size_t *payload_length);
#endif
