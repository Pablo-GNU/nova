#ifndef NOVA_QUIET_SYNC_H
#define NOVA_QUIET_SYNC_H

#include <stdint.h>

typedef struct {
    uint64_t next_request;
    uint32_t delay;
    int snapshot;
    char change_id[27];
} nova_quiet_sync;

void nova_quiet_sync_reset(nova_quiet_sync *sync);
int nova_quiet_sync_request(nova_quiet_sync *sync, int connected, uint64_t now);
void nova_quiet_sync_snapshot(nova_quiet_sync *sync, int accepted);
void nova_quiet_sync_change(nova_quiet_sync *sync, const char *id);
int nova_quiet_sync_result(nova_quiet_sync *sync, const char *ref, int ok);
int nova_quiet_sync_value(int connected, int snapshot, int clock_valid, int core_active,
                          int local_active);

#endif
