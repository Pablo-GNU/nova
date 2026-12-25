#include "ui/bound_record.h"
#include <string.h>

static int text_valid(bound_slice s)
{
    return s.data && s.length && s.length <= BOUND_MAX_TEXT &&
           !memchr(s.data, 0, s.length);
}

static int put_slice(uint8_t *out, size_t capacity, size_t *pos, bound_slice s)
{
    if (!s.data || !s.length || s.length > 65535 || *pos > capacity ||
        capacity - *pos < 4 || s.length > capacity - *pos - 4) return 0;
    uint32_t n = (uint32_t)s.length;
    for (unsigned i = 0; i < 4; i++) out[*pos + i] = (uint8_t)(n >> (8 * i));
    *pos += 4;
    memcpy(out + *pos, s.data, s.length);
    *pos += s.length;
    return 1;
}

static int get_slice(bound_slice *out, const uint8_t *data, size_t length, size_t *pos)
{
    if (*pos > length || length - *pos < 4) return 0;
    uint32_t n = 0;
    for (unsigned i = 0; i < 4; i++) n |= (uint32_t)data[*pos + i] << (8 * i);
    *pos += 4;
    if (!n || n > 65535 || n > length - *pos) return 0;
    out->data = data + *pos;
    out->length = n;
    *pos += n;
    return 1;
}

size_t bound_record_encode(uint8_t *out, size_t capacity, const bound_record *record)
{
    if (!out || !record || !record->count || record->count > BOUND_MAX_ADDRS ||
        !text_valid(record->node) || capacity < 1) return 0;
    for (size_t i = 0; i < record->count; i++) {
        if (!text_valid(record->addresses[i])) return 0;
    }
    out[0] = (uint8_t)record->count;
    size_t pos = 1;
    if (!put_slice(out, capacity, &pos, record->node)) return 0;
    for (size_t i = 0; i < record->count; i++) {
        if (!put_slice(out, capacity, &pos, record->addresses[i])) return 0;
    }
    if (!put_slice(out, capacity, &pos, record->ca) ||
        !put_slice(out, capacity, &pos, record->certificate)) return 0;
    return pos;
}

int bound_record_decode(bound_record *out, const uint8_t *data, size_t length)
{
    if (!out || !data || !length || !data[0] || data[0] > BOUND_MAX_ADDRS) return 0;
    bound_record tmp = {0};
    tmp.count = data[0];
    size_t pos = 1;
    if (!get_slice(&tmp.node, data, length, &pos) || !text_valid(tmp.node)) return 0;
    for (size_t i = 0; i < tmp.count; i++) {
        if (!get_slice(&tmp.addresses[i], data, length, &pos) ||
            !text_valid(tmp.addresses[i])) return 0;
    }
    if (!get_slice(&tmp.ca, data, length, &pos) ||
        !get_slice(&tmp.certificate, data, length, &pos) || pos != length) return 0;
    *out = tmp;
    return 1;
}
