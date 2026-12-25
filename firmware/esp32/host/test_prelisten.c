#include <assert.h>
#include "prelisten.h"

int main(void)
{
    prelisten_state state = {0};
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 0, 1) == PRELISTEN_RESTART);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 100, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_POLL, 1999, 1) == PRELISTEN_KEEP);
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 1999, 1) == PRELISTEN_ADOPT);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 2000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 3900, 1) == PRELISTEN_RESTART);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 4000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_CANCEL, 4001, 1) == PRELISTEN_STOP);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 5000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_CANCEL, 5001, 1) == PRELISTEN_STOP);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 6000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_POLL, 6001, 0) == PRELISTEN_STOP);
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 6002, 1) == PRELISTEN_RESTART);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 7000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 7001, 1) == PRELISTEN_KEEP);
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 7002, 0) == PRELISTEN_RESTART);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 8000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_POLL, 9900, 1) == PRELISTEN_STOP);
    return 0;
}
