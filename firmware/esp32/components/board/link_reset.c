#include "link_reset.h"

#include <stdatomic.h>
#include <stdint.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "crypto_lock.h"
#include "identity_store.h"
#include "tailscale.h"
#include "ui/links_view.h"
#include "ui/record.h"
#include "unlink.h"

/* 0: idle, 1: running, 2: result ready. */
static atomic_int state;
static unsigned result;
static atomic_int nova_gone;

static void reset_task(void *arg)
{
    unsigned targets = (unsigned)(uintptr_t)arg;
    unsigned succeeded = 0;
    if (targets & LINKS_TARGET_NOVA) {
        crypto_lock();
        int unlinked = unlink_nova();
        if (unlinked) succeeded |= LINKS_TARGET_NOVA;
        atomic_store(&nova_gone, unlink_nova_gone(unlinked));
        crypto_unlock();
    }
    if ((targets & LINKS_TARGET_TAILSCALE) && tailscale_reset()) succeeded |= LINKS_TARGET_TAILSCALE;
    result = succeeded;
    atomic_store(&state, 2);
    vTaskDelete(NULL);
}

int link_reset_start(unsigned targets)
{
    int expected = 0;
    if (!atomic_compare_exchange_strong(&state, &expected, 1)) return 0;
    if (xTaskCreate(reset_task, "link_reset", 8192, (void *)(uintptr_t)targets, 3, NULL) != pdPASS) {
        atomic_store(&state, 0);
        return 0;
    }
    return 1;
}

int link_reset_nova_gone(void)
{
    return atomic_load(&nova_gone);
}

int link_reset_poll(unsigned *succeeded)
{
    if (atomic_load(&state) != 2) return 0;
    if (succeeded) *succeeded = result;
    atomic_store(&state, 0);
    return 1;
}
