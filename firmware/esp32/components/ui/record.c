#include "ui/record.h"
#include <string.h>

static uint32_t checksum(const uint8_t *data, size_t length)
{
    uint32_t crc = 0xffffffffu;
    for (size_t i = 0; i < length; i++) {
        crc ^= data[i];
        for (int bit = 0; bit < 8; bit++) {
            crc = (crc >> 1) ^ (0xedb88320u & (0u - (crc & 1u)));
        }
    }
    return ~crc;
}

static void put32(uint8_t *p, uint32_t v)
{
    p[0] = (uint8_t)v;
    p[1] = (uint8_t)(v >> 8);
    p[2] = (uint8_t)(v >> 16);
    p[3] = (uint8_t)(v >> 24);
}

static uint32_t get32(const uint8_t *p)
{
    return (uint32_t)p[0] | (uint32_t)p[1] << 8 |
           (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}

size_t record_encode(uint8_t *out, size_t capacity, unsigned type,
                     const uint8_t *payload, size_t length)
{
    if (!out || !payload || !length || length > UINT32_MAX || capacity < RECORD_HEADER_SIZE ||
        length > capacity - RECORD_HEADER_SIZE || (type != RECORD_KEY && type != RECORD_BOUND)) {
        return 0;
    }
    memcpy(out, "NVR1", 4);
    put32(out + 4, type);
    put32(out + 8, (uint32_t)length);
    put32(out + 12, checksum(payload, length));
    memcpy(out + RECORD_HEADER_SIZE, payload, length);
    return RECORD_HEADER_SIZE + length;
}

int record_decode(const uint8_t *data, size_t length, unsigned type,
                  const uint8_t **payload, size_t *payload_length)
{
    if (!data || !payload || !payload_length || length < RECORD_HEADER_SIZE ||
        (type != RECORD_KEY && type != RECORD_BOUND) || memcmp(data, "NVR1", 4) ||
        get32(data + 4) != type || !get32(data + 8) ||
        get32(data + 8) != length - RECORD_HEADER_SIZE ||
        get32(data + 12) != checksum(data + RECORD_HEADER_SIZE, length - RECORD_HEADER_SIZE)) {
        return 0;
    }
    *payload = data + RECORD_HEADER_SIZE;
    *payload_length = length - RECORD_HEADER_SIZE;
    return 1;
}
