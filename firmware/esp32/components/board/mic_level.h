#ifndef BOARD_MIC_LEVEL_H
#define BOARD_MIC_LEVEL_H

#include <stddef.h>
#include <stdint.h>

unsigned mic_level_update(const int16_t *samples, size_t count, unsigned previous);

#endif
