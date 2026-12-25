#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "ui/voice_status.h"

static void check_text(const char *text, const char *expected)
{
    assert(text && !strcmp(text, expected));
    char lines[3][160];
    int truncated = 0;
    assert(voice_wrap(text, lines, &truncated) > 0);
    assert(!truncated);
}

int main(void)
{
    const char *offline[] = {
        "Conectando con Nova", "Revisa tu wifi", "Esperando la hora",
        "Conectando con Nova", "Tu acceso aún no es válido", "Tu acceso ha caducado",
        "Conectando con Nova", NULL, "Intentando conectar"
    };
    for (int link = NOVA_LINK_STOPPED; link <= NOVA_LINK_WAITING; link++) {
        if (link == NOVA_LINK_CONNECTED) {
            continue;
        }
        for (int voice = NOVA_VOICE_OFFLINE; voice <= NOVA_VOICE_SPEAKING; voice++) {
            voice_status value = voice_status_map(link, NOVA_LINK_REASON_NONE, voice,
                                                   NOVA_VOICE_REASON_NONE, 0, 0, 0);
            assert(value.screen == VOICE_OFFLINE && !value.accepts_press);
            check_text(value.text, offline[link]);
        }
    }
    for (int reason = NOVA_LINK_REASON_NONE; reason <= NOVA_LINK_REASON_RESOURCE; reason++) {
        voice_status value = voice_status_map(NOVA_LINK_WAITING, reason, NOVA_VOICE_IDLE,
                                               NOVA_VOICE_REASON_NONE, 0, 0, 0);
        assert(value.screen == VOICE_OFFLINE && !value.accepts_press);
        check_text(value.text, reason == NOVA_LINK_REASON_REFUSED ?
                   "Nova no acepta este dispositivo" : "Intentando conectar");
    }
    const voice_screen screens[] = {
        VOICE_OFFLINE, VOICE_IDLE, VOICE_LISTENING, VOICE_THINKING, VOICE_SPEAKING
    };
    for (int voice = NOVA_VOICE_OFFLINE; voice <= NOVA_VOICE_SPEAKING; voice++) {
        for (int present = 0; present < 4; present++) {
            voice_status value = voice_status_map(NOVA_LINK_CONNECTED, NOVA_LINK_REASON_NONE,
                voice, NOVA_VOICE_REASON_NONE, present & 1, present & 2, 0);
            assert(value.screen == screens[voice]);
            assert(value.accepts_press == (voice != NOVA_VOICE_OFFLINE));
            assert(!value.text);
        }
    }
    for (int reason = NOVA_VOICE_REASON_NONE; reason <= NOVA_VOICE_REASON_PLAYBACK; reason++) {
        voice_status value = voice_status_map(NOVA_LINK_CONNECTED, NOVA_LINK_REASON_NONE,
                                               NOVA_VOICE_IDLE, reason, 0, 0, 0);
        assert(value.accepts_press);
        if (reason == NOVA_VOICE_REASON_NOTHING_HEARD) {
            assert(value.screen == VOICE_IDLE);
            check_text(value.text, "No te he oído");
        } else if (reason == NOVA_VOICE_REASON_CORE_ERROR ||
                   reason == NOVA_VOICE_REASON_PLAYBACK) {
            assert(value.screen == VOICE_ERROR);
            check_text(value.text, reason == NOVA_VOICE_REASON_PLAYBACK ?
                       "No puedo reproducir la respuesta" : "No puedo responder ahora");
        } else if (reason == NOVA_VOICE_REASON_REJECTED) {
            assert(value.screen == VOICE_IDLE);
            check_text(value.text, "No puedo escucharte ahora");
        } else if (reason == NOVA_VOICE_REASON_TIMEOUT) {
            assert(value.screen == VOICE_IDLE);
            check_text(value.text, "La espera ha sido demasiado larga");
        } else if (reason == NOVA_VOICE_REASON_CONNECTION_LOST) {
            assert(value.screen == VOICE_IDLE);
            check_text(value.text, "Se perdió la conexión");
        } else {
            assert(value.screen == VOICE_IDLE && !value.text);
        }
    }
    for (int voice = NOVA_VOICE_IDLE; voice <= NOVA_VOICE_SPEAKING; voice++) {
        voice_status value = voice_status_map(NOVA_LINK_CONNECTED, NOVA_LINK_REASON_NONE,
                                               voice, NOVA_VOICE_REASON_NONE, 0, 0, 1);
        assert(value.accepts_press == (voice != NOVA_VOICE_IDLE));
    }
    voice_status offline_muted = voice_status_map(NOVA_LINK_NETWORK_DOWN, NOVA_LINK_REASON_NONE,
                                                   NOVA_VOICE_IDLE, NOVA_VOICE_REASON_NONE,
                                                   0, 0, 1);
    check_text(offline_muted.text, "Revisa tu wifi");
    assert(!offline_muted.accepts_press);
    puts("voice status: ok");
    return 0;
}
