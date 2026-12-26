#ifndef HOST_ESP_RANDOM_H
#define HOST_ESP_RANDOM_H
#include <stddef.h>
#include <string.h>
static inline void esp_fill_random(void *buffer, size_t length)
{
    memset(buffer, 1, length);
}
#endif
