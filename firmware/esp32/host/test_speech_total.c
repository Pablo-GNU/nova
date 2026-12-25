#include <assert.h>
#include <stdint.h>
#include "speech_total.h"

int main(void)
{
    speech_total_state state = {0};
    uint64_t played;
    uint64_t total;
    speech_total_update(&state, 1, 10, 30, 0, &played, &total);
    assert(played == 30 && total == 0);
    speech_total_update(&state, 1, 10, 100, 100, &played, &total);
    assert(played == 100 && total == 100);
    speech_total_update(&state, 1, 11, 20, 0, &played, &total);
    assert(played == 120 && total == 0);
    speech_total_update(&state, 1, 11, 50, 50, &played, &total);
    assert(played == 150 && total == 150);
    speech_total_update(&state, 2, 11, 0, 0, &played, &total);
    assert(played == 0 && total == 0);
    return 0;
}
