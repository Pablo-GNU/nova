#include "ui/audio_io_policy.h"

void audio_io_init(audio_io_policy *policy)
{
    *policy = (audio_io_policy){0};
}

audio_io_decision audio_io_transfer(audio_io_policy *policy, uint64_t now_ms, int complete)
{
    if (complete) {
        policy->failing = 0;
        return AUDIO_IO_CONTINUE;
    }
    if (!policy->failing) {
        policy->failing = 1;
        policy->failed_at = now_ms;
    }
    return now_ms - policy->failed_at >= 1000 ? AUDIO_IO_REOPEN : AUDIO_IO_WAIT;
}

uint32_t audio_io_backoff(audio_io_policy *policy)
{
    uint32_t delay = policy->backoff_ms ? policy->backoff_ms : 1000;
    policy->backoff_ms = delay >= 15000 ? 30000 : delay * 2;
    return delay;
}

int audio_io_advance(size_t *offset, size_t total, size_t transferred)
{
    if (!offset || *offset > total || transferred > total - *offset) return 0;
    *offset += transferred;
    return 1;
}

void audio_io_opened(audio_io_policy *policy)
{
    policy->failing = 0;
    policy->backoff_ms = 0;
}
