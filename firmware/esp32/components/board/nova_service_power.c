#include "nova_service_power.h"

power_voice nova_service_power_voice(nova_voice_state state)
{
    switch (state)
    {
    case NOVA_VOICE_OFFLINE:
        return POWER_VOICE_OFFLINE;
    case NOVA_VOICE_IDLE:
        return POWER_VOICE_IDLE;
    case NOVA_VOICE_LISTENING:
        return POWER_VOICE_LISTENING;
    case NOVA_VOICE_THINKING:
        return POWER_VOICE_THINKING;
    case NOVA_VOICE_SPEAKING:
        return POWER_VOICE_SPEAKING;
    }
    return POWER_VOICE_OFFLINE;
}
