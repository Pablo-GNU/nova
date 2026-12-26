#include "nova_quiet_sync.h"

#include <assert.h>
#include <stdio.h>

int main(void)
{
    nova_quiet_sync sync = {0};
    assert(!nova_quiet_sync_request(&sync, 0, 0));
    assert(nova_quiet_sync_request(&sync, 1, 100));
    assert(!nova_quiet_sync_request(&sync, 1, 5099));
    assert(nova_quiet_sync_request(&sync, 1, 5100));
    assert(!nova_quiet_sync_request(&sync, 1, 15099));
    assert(nova_quiet_sync_request(&sync, 1, 15100));
    assert(nova_quiet_sync_request(&sync, 1, 35100));
    assert(nova_quiet_sync_request(&sync, 1, 75100));
    assert(!nova_quiet_sync_request(&sync, 1, 135099));
    assert(nova_quiet_sync_request(&sync, 1, 135100));
    nova_quiet_sync_snapshot(&sync, 1);
    assert(!nova_quiet_sync_request(&sync, 1, 999999));
    nova_quiet_sync_snapshot(&sync, 0);
    assert(nova_quiet_sync_request(&sync, 1, 999999));
    nova_quiet_sync_change(&sync, "change");
    assert(!nova_quiet_sync_result(&sync, "get", 0));
    assert(nova_quiet_sync_result(&sync, "change", 0));
    assert(!nova_quiet_sync_result(&sync, "change", 0));
    nova_quiet_sync_change(&sync, "next");
    assert(!nova_quiet_sync_result(&sync, "next", 1));
    assert(nova_quiet_sync_value(1, 1, 0, 1, 0) == 1);
    assert(nova_quiet_sync_value(1, 1, 0, 0, 1) == 0);
    assert(nova_quiet_sync_value(0, 1, 0, 0, 1) == 1);
    assert(nova_quiet_sync_value(1, 0, 0, 0, 1) == 1);
    assert(nova_quiet_sync_value(1, 1, 1, 0, 1) == 0);
    nova_quiet_sync_reset(&sync);
    assert(nova_quiet_sync_request(&sync, 1, 1000000));
    assert(!nova_quiet_sync_result(&sync, "next", 0));
    puts("quiet sync: PASS");
    return 0;
}
