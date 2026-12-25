#include <assert.h>
#include <stdint.h>
#include "mic_level.h"

int main(void)
{
    int16_t samples[] = {40, -40, 40, -40};
    assert(mic_level_update(samples, 4, 0) == 0);
    samples[0] = 600;
    samples[1] = -600;
    samples[2] = 600;
    samples[3] = -600;
    assert(mic_level_update(samples, 4, 0) == 100);
    samples[0] = 320;
    samples[1] = -320;
    samples[2] = 320;
    samples[3] = -320;
    assert(mic_level_update(samples, 4, 0) == 50);
    assert(mic_level_update(samples, 4, 100) == 93);
    assert(mic_level_update(NULL, 0, 0) == 0);
    return 0;
}
