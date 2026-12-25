#include "ui/speech_scroll.h"

/* Calculate floor(a * b / divisor) without overflowing, for b <= divisor. */
static uint64_t fraction(uint64_t a, uint64_t b, uint64_t divisor)
{
    uint64_t result = 0;
    uint64_t remainder = 0;
    for (unsigned bit = 64; bit > 0; --bit) {
        uint64_t carry = remainder >= divisor - remainder;
        remainder = carry ? remainder - (divisor - remainder) : remainder + remainder;
        result = result * 2 + carry;
        if ((a >> (bit - 1)) & 1) {
            carry = remainder >= divisor - b;
            remainder = carry ? remainder - (divisor - b) : remainder + b;
            result += carry;
        }
    }
    return result;
}

void speech_scroll_reset(speech_scroll *state)
{
    if (state) {
        state->first_line = 0;
    }
}

size_t speech_scroll_update(speech_scroll *state, size_t lines, const uint64_t *offsets,
                            uint64_t characters, uint64_t played, uint64_t total,
                            size_t visible)
{
    if (!state || !offsets || !lines || !visible) {
        return 0;
    }
    uint64_t position;
    if (total) {
        position = fraction(characters, played > total ? total : played, total);
    } else {
        uint64_t seconds = played / 16000;
        position = seconds > UINT64_MAX / 15 ? UINT64_MAX : seconds * 15;
        uint64_t extra = (played % 16000) * 15 / 16000;
        position = position > UINT64_MAX - extra ? UINT64_MAX : position + extra;
        if (position > characters) {
            position = characters;
        }
    }
    size_t line = 0;
    while (line + 1 < lines && offsets[line + 1] <= position) {
        ++line;
    }
    size_t first = line ? line - 1 : 0;
    size_t max_first = lines > visible ? lines - visible : 0;
    if (first > max_first) {
        first = max_first;
    }
    if (first < state->first_line) {
        first = state->first_line;
    }
    state->first_line = first;
    return first;
}
