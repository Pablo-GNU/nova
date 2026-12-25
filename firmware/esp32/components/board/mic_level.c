#include "mic_level.h"
#include <math.h>

unsigned mic_level_update(const int16_t *samples, size_t count, unsigned previous)
{
    uint64_t energy = 0;
    for (size_t i = 0; i < count; i++) {
        int32_t sample = samples[i];
        energy += (uint64_t)(sample * sample);
    }
    unsigned rms = count ? (unsigned)sqrt((double)(energy / count)) : 0;
    unsigned level = 0;
    if (rms >= 600) {
        level = 100;
    } else if (rms > 40) {
        level = (rms - 40) * 100 / 560;
    }
    if (level < previous) {
        level = (previous * 7 + level) / 8;
    }
    return level;
}
