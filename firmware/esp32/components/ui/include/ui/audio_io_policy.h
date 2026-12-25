#ifndef UI_AUDIO_IO_POLICY_H
#define UI_AUDIO_IO_POLICY_H
#include <stddef.h>
#include <stdint.h>

typedef enum { AUDIO_IO_CONTINUE, AUDIO_IO_REOPEN, AUDIO_IO_WAIT } audio_io_decision;
typedef struct {
    uint64_t failed_at;
    uint32_t backoff_ms;
    int failing;
} audio_io_policy;

void audio_io_init(audio_io_policy *policy);
audio_io_decision audio_io_transfer(audio_io_policy *policy, uint64_t now_ms, int complete);
uint32_t audio_io_backoff(audio_io_policy *policy);
void audio_io_opened(audio_io_policy *policy);
int audio_io_advance(size_t *offset, size_t total, size_t transferred);
#endif
