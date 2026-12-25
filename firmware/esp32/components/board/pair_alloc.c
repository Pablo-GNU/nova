#include "pair_alloc.h"
#include "crypto_lock.h"
#include <stdlib.h>
#include "cJSON.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "wolfssl/ssl.h"

static void *psram_alloc(size_t size)
{
    void *p = heap_caps_malloc(size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!p) p = heap_caps_malloc(size, MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
    return p;
}

static void *psram_realloc(void *ptr, size_t size)
{
    if (!ptr) return psram_alloc(size);
    if (!size) {
        free(ptr);
        return NULL;
    }
    void *p = heap_caps_realloc(ptr, size, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!p) p = heap_caps_realloc(ptr, size, MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
    return p;
}

int pair_alloc_init(void)
{
    if (crypto_lock_init() != 0) return -1;
    unsigned before = heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
    if (wolfSSL_SetAllocators(psram_alloc, free, psram_realloc) != 0) return -1;
    cJSON_Hooks hooks = {psram_alloc, free};
    cJSON_InitHooks(&hooks);
    if (wolfSSL_Init() != WOLFSSL_SUCCESS) return -1;
    unsigned after = heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
    ESP_LOGI("pair", "allocator internal before=%u after=%u", before, after);
    return 0;
}
