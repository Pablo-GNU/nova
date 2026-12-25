#include "ui/speech_scroll.h"

#include <assert.h>
#include <stdint.h>
#include <stdio.h>

int main(void)
{
    speech_scroll state = {0};
    const uint64_t offsets[] = {0, 10, 20, 30, 40, 50, 60, 70};
    assert(speech_scroll_update(&state, 2, offsets, 20, 20, 20, 3) == 0);
    assert(speech_scroll_update(&state, 3, offsets, 30, 30, 30, 3) == 0);
    assert(speech_scroll_update(&state, 8, offsets, 80, 0, 100, 3) == 0);
    assert(speech_scroll_update(&state, 8, offsets, 80, 25, 100, 3) == 1);
    assert(speech_scroll_update(&state, 8, offsets, 80, 50, 100, 3) == 3);
    assert(speech_scroll_update(&state, 8, offsets, 80, 75, 100, 3) == 5);
    assert(speech_scroll_update(&state, 8, offsets, 80, 100, 100, 3) == 5);
    speech_scroll_reset(&state);
    assert(speech_scroll_update(&state, 8, offsets, 80, 32000, 0, 3) == 2);
    assert(speech_scroll_update(&state, 8, offsets, 80, 32000, 160000, 3) == 2);
    assert(speech_scroll_update(&state, 8, offsets, 160, 32000, 160000, 3) == 2);
    speech_scroll_reset(&state);
    const uint64_t accents[] = {0, 3, 6, 9}; /* code points in "áéí óúñ ..." */
    assert(speech_scroll_update(&state, 4, accents, 12, 6, 12, 3) == 1);
    speech_scroll_reset(&state);
    assert(speech_scroll_update(&state, 0, NULL, 0, 0, 0, 3) == 0);
    assert(speech_scroll_update(&state, 8, offsets, 0, 0, 0, 0) == 0);
    assert(speech_scroll_update(&state, 8, offsets, UINT64_MAX, UINT64_MAX / 2,
                                UINT64_MAX, 3) == 5);
    puts("speech scroll: passed");
    return 0;
}
