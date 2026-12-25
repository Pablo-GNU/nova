#ifndef NOVA_READER_H
#define NOVA_READER_H
#include <stddef.h>

typedef struct {
    char *buffer;
    size_t capacity, length;
    int active, oversized;
} nova_reader_t;
enum { NOVA_READER_MESSAGE = 1, NOVA_READER_OVERSIZED = 2 };
void nova_reader_init(nova_reader_t *, char *, size_t);
int nova_reader_start(nova_reader_t *);
int nova_reader_feed(nova_reader_t *, const void *, size_t);
int nova_reader_end(nova_reader_t *, size_t *);
#endif
