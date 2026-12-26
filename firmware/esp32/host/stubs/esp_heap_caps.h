#ifndef HOST_ESP_HEAP_CAPS_H
#define HOST_ESP_HEAP_CAPS_H
#include <stdlib.h>
#define MALLOC_CAP_SPIRAM 1
#define MALLOC_CAP_8BIT 2
#ifdef HOST_HEAP_TEST
void *host_heap_caps_malloc(size_t size);
#endif
static inline void *heap_caps_malloc(size_t size, int caps)
{
    (void)caps;
#ifdef HOST_HEAP_TEST
    return host_heap_caps_malloc(size);
#else
    return malloc(size);
#endif
}
#endif
