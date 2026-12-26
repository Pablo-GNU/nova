#include "nova_quiet_sync.h"

#include <string.h>

void nova_quiet_sync_reset(nova_quiet_sync *sync)
{
    memset(sync, 0, sizeof(*sync));
}

int nova_quiet_sync_request(nova_quiet_sync *sync, int connected, uint64_t now)
{
    if (!connected || sync->snapshot || (sync->delay && now < sync->next_request)) {
        return 0;
    }
    if (!sync->delay) {
        sync->delay = 5000;
    } else if (sync->delay < 60000) {
        sync->delay *= 2;
        if (sync->delay > 60000) {
            sync->delay = 60000;
        }
    }
    sync->next_request = now + sync->delay;
    return 1;
}

void nova_quiet_sync_snapshot(nova_quiet_sync *sync, int accepted)
{
    sync->snapshot = accepted;
}

void nova_quiet_sync_change(nova_quiet_sync *sync, const char *id)
{
    size_t length = strlen(id);
    if (length >= sizeof(sync->change_id)) {
        length = sizeof(sync->change_id) - 1;
    }
    memcpy(sync->change_id, id, length);
    sync->change_id[length] = '\0';
}

int nova_quiet_sync_result(nova_quiet_sync *sync, const char *ref, int ok)
{
    if (!ref || !sync->change_id[0] || strcmp(sync->change_id, ref)) {
        return 0;
    }
    sync->change_id[0] = '\0';
    return !ok;
}

int nova_quiet_sync_value(int connected, int snapshot, int clock_valid, int core_active,
                          int local_active)
{
    if (connected && snapshot) {
        return core_active;
    }
    (void)clock_valid;
    return local_active;
}
