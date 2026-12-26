#include <assert.h>
#include "nova_service_power.h"

int main(void)
{
    assert(nova_service_power_voice(NOVA_VOICE_OFFLINE) == POWER_VOICE_OFFLINE);
    assert(nova_service_power_voice(NOVA_VOICE_IDLE) == POWER_VOICE_IDLE);
    assert(nova_service_power_voice(NOVA_VOICE_LISTENING) == POWER_VOICE_LISTENING);
    assert(nova_service_power_voice(NOVA_VOICE_THINKING) == POWER_VOICE_THINKING);
    assert(nova_service_power_voice(NOVA_VOICE_SPEAKING) == POWER_VOICE_SPEAKING);
    assert(nova_service_power_voice((nova_voice_state)99) == POWER_VOICE_OFFLINE);
    return 0;
}
