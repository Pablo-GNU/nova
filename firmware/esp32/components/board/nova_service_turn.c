#include "nova_service_turn.h"

#include "audio.h"
#include "nova_audio.h"
#include "nova_wake.h"
#include "power_board.h"
#include "turn_report.h"

static bool starting;

bool nova_service_turn_starting(void)
{
    return starting;
}

nova_service_wake_result nova_service_turn_wake(nova_voice *voice, unsigned mean,
                                                 bool wake_protocol)
{
    nova_service_wake_result result = {0};
    power_board_raise();
    result.drop_reason = 1;
    if (wake_protocol)
    {
        result.wake = nova_audio_prelisten(true);
        audio_preroll_stats(&result.preroll_samples, &result.copy_us);
        if (nova_wake_accept(mean, result.wake))
        {
            result.drop_reason = 2;
            turn_report_begin(1, mean, result.wake ? result.preroll_samples : 0);
            nova_audio_report_begin();
            starting = true;
            result.started = result.wake ? nova_voice_start_wake(voice) : nova_voice_start(voice);
            starting = false;
            if (result.started != 1)
            {
                turn_report_discard();
            }
        }
        if (result.started != 1)
        {
            nova_audio_mic(0, 0, false);
        }
    }
    else if (nova_wake_accept(mean, false))
    {
        result.drop_reason = 2;
        turn_report_begin(1, mean, 0);
        nova_audio_report_begin();
        starting = true;
        result.started = nova_voice_start(voice);
        starting = false;
        if (result.started != 1)
        {
            turn_report_discard();
        }
        if (result.started == 1)
        {
            (void)nova_audio_prelisten(false);
            audio_preroll_stats(&result.preroll_samples, &result.copy_us);
        }
    }
    if (result.started == 1) result.drop_reason = 0;
    return result;
}

void nova_service_turn_press(nova_voice *voice)
{
    power_board_raise();
    starting = true;
    nova_voice_press(voice);
    starting = false;
    if (nova_voice_status(voice) && nova_voice_status(voice)->state == NOVA_VOICE_LISTENING &&
        !turn_report_active())
    {
        turn_report_begin(0, 0, 0);
        nova_audio_report_begin();
    }
}
