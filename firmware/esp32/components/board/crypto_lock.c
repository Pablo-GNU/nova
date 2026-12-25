#include "crypto_lock.h"

#include <stdatomic.h>
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"

static SemaphoreHandle_t mutex;
static atomic_int session_active;

int crypto_lock_init(void)
{
    if (mutex) {
        return 0;
    }
    mutex = xSemaphoreCreateMutex();
    return mutex ? 0 : -1;
}

void crypto_lock(void)
{
    xSemaphoreTake(mutex, portMAX_DELAY);
}

void crypto_unlock(void)
{
    xSemaphoreGive(mutex);
}

void crypto_session_set(int active)
{
    atomic_store(&session_active, !!active);
}

int crypto_session_active(void)
{
    return atomic_load(&session_active);
}
