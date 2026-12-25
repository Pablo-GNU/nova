#include "nova/reader.h"
#include <string.h>
void nova_reader_init(nova_reader_t *r, char *buffer, size_t capacity) {
    if (r) { r->buffer = buffer; r->capacity = capacity; r->length = 0; r->active = 0; r->oversized = 0; }
}
int nova_reader_start(nova_reader_t *r) {
    if (!r || r->active || (r->capacity && !r->buffer)) return -1;
    r->length = 0; r->oversized = 0; r->active = 1; return 0;
}
int nova_reader_feed(nova_reader_t *r, const void *data, size_t len) {
    if (!r || !r->active || (len && !data)) return -1;
    if (!r->oversized) {
        if (len > r->capacity - r->length) r->oversized = 1;
        else { if (len) memcpy(r->buffer + r->length, data, len); r->length += len; }
    }
    return 0;
}
int nova_reader_end(nova_reader_t *r, size_t *len) {
    if (!r || !r->active || !len) return -1;
    r->active = 0; *len = r->oversized ? 0 : r->length;
    return r->oversized ? NOVA_READER_OVERSIZED : NOVA_READER_MESSAGE;
}
