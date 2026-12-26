#include "nova_service_turn.h"

#include "audio.h"
#include "nova_audio.h"
#include "nova_wake.h"
#include "power_board.h"

nova_service_wake_result nova_service_turn_wake(nova_voice *voice, unsigned mean,
                                                 bool wake_protocol)
{
    nova_service_wake_result result = {0};
    power_board_raise();
    if (wake_protocol)
    {
        result.wake = nova_audio_prelisten(true);
        audio_preroll_stats(&result.preroll_samples, &result.copy_us);
        if (nova_wake_accept(mean, result.wake))
        {
            result.started = result.wake ? nova_voice_start_wake(voice) : nova_voice_start(voice);
        }
        if (result.started != 1)
        {
            nova_audio_mic(0, 0, false);
        }
    }
    else if (nova_wake_accept(mean, false))
    {
        result.started = nova_voice_start(voice);
        if (result.started == 1)
        {
            (void)nova_audio_prelisten(false);
            audio_preroll_stats(&result.preroll_samples, &result.copy_us);
        }
    }
    return result;
}

void nova_service_turn_press(nova_voice *voice)
{
    power_board_raise();
    nova_voice_press(voice);
}
