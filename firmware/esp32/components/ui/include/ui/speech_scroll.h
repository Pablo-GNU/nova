#ifndef UI_SPEECH_SCROLL_H
#define UI_SPEECH_SCROLL_H

#include <stddef.h>
#include <stdint.h>

typedef struct {
    size_t first_line;
} speech_scroll;

void speech_scroll_reset(speech_scroll *state);
size_t speech_scroll_update(speech_scroll *state, size_t lines, const uint64_t *offsets,
                            uint64_t characters, uint64_t played, uint64_t total,
                            size_t visible);

#endif
