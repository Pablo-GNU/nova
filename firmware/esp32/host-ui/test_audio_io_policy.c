#include "ui/audio_io_policy.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

int main(void)
{
    audio_io_policy policy;
    audio_io_init(&policy);
    assert(audio_io_transfer(&policy, 0, 0) == AUDIO_IO_WAIT);
    assert(audio_io_transfer(&policy, 999, 0) == AUDIO_IO_WAIT);
    assert(audio_io_transfer(&policy, 1000, 0) == AUDIO_IO_REOPEN);
    assert(audio_io_backoff(&policy) == 1000);
    assert(audio_io_backoff(&policy) == 2000);
    assert(audio_io_backoff(&policy) == 4000);
    assert(audio_io_backoff(&policy) == 8000);
    assert(audio_io_backoff(&policy) == 16000);
    assert(audio_io_backoff(&policy) == 30000);
    assert(audio_io_backoff(&policy) == 30000);
    audio_io_opened(&policy);
    assert(audio_io_backoff(&policy) == 1000);
    assert(audio_io_transfer(&policy, 2000, 0) == AUDIO_IO_WAIT);
    assert(audio_io_transfer(&policy, 2900, 1) == AUDIO_IO_CONTINUE);
    assert(audio_io_transfer(&policy, 3800, 0) == AUDIO_IO_WAIT);
    assert(audio_io_transfer(&policy, 4799, 0) == AUDIO_IO_WAIT);
    assert(audio_io_transfer(&policy, 4800, 0) == AUDIO_IO_REOPEN);
    const uint8_t frames[] = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12};
    const size_t parts[] = {1, 2, 4, 5};
    uint8_t copied[sizeof frames] = {0};
    size_t offset = 0;
    for (size_t i = 0; i < sizeof parts / sizeof parts[0]; i++) {
        memcpy(copied + offset, frames + offset, parts[i]);
        assert(audio_io_advance(&offset, sizeof frames, parts[i]));
    }
    assert(offset == sizeof frames && !memcmp(copied, frames, sizeof frames));
    assert(!audio_io_advance(&offset, sizeof frames, 1));
    assert(offset == sizeof frames);
    puts("audio I/O policy: PASS");
    return 0;
}
